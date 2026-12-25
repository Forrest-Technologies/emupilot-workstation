//! Client for QEMU's D-Bus display, attached to a running QEMU through its monitor.
//!
//! There are two connections. We call QEMU on one of them, to pass on keys and the mouse. QEMU calls us on the
//! other to say where the screen is in memory and which part of it changed.

use std::io::{self, BufReader, Write};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::mpsc::{Sender, channel};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::Duration;

use anyhow::{Context, Result, bail};
use serde_json::json;
use windows::Win32::Foundation::HANDLE;

use super::{
    Area, CursorShape, Display, DisplayEvent, Frame, Link, MAX_DIMENSION, Mapping, OnEvent, Outbox, Outgoing, Shared,
    button, deliver,
};
use crate::base64;
use crate::dbus::{Args, Body, ERROR, Message, PROPERTIES, RETURN, SIGNAL, Value, sign_in};
use crate::net::Stream;
use crate::qmp::Qmp;

const CONSOLE: &str = "/org/qemu/Display1/Console_0";
const I_CONSOLE: &str = "org.qemu.Display1.Console";
const I_KEYBOARD: &str = "org.qemu.Display1.Keyboard";
const I_MOUSE: &str = "org.qemu.Display1.Mouse";
const I_LISTENER: &str = "org.qemu.Display1.Listener";
const I_MAP: &str = "org.qemu.Display1.Listener.Win32.Map";

const PATIENCE: Duration = Duration::from_secs(5);

/// Our buttons in QEMU's order.
const BUTTONS: [u8; 7] =
    [button::LEFT, button::MIDDLE, button::RIGHT, button::WHEEL_UP, button::WHEEL_DOWN, button::SIDE, button::EXTRA];

pub fn connect(qmp: &Qmp, process: u32, on_event: OnEvent) -> Result<Display> {
    let (mut stream, theirs) = Stream::pair()?;
    let info = base64::encode(&theirs.share_with(process)?);
    qmp.execute("get-win32-socket", json!({ "info": info, "fdname": "display" }))?;
    drop(theirs);
    qmp.execute("add_client", json!({ "protocol": "@dbus-display", "fdname": "display" }))?;
    stream.set_read_timeout(Some(PATIENCE))?;
    sign_in(&mut stream)?;

    let shared = Arc::new(Shared::new(Frame::blank(640, 480)));
    let mut reader = BufReader::new(stream.clone());
    let mut serial = 0;
    let mut ask = |mut call: Message| -> Result<Message> {
        serial += 1;
        call.serial = serial;
        stream.write_all(&call.encode())?;
        let mut answer = Message::default();
        loop {
            answer.read(&mut reader).with_context(|| format!("waiting for {}", call.member))?;
            match answer.kind {
                RETURN if answer.answers == serial => return Ok(answer),
                ERROR if answer.answers == serial => {
                    bail!("QEMU refused {}: {}", call.member, answer.args().str().unwrap_or_default())
                }
                _ => {}
            }
        }
    };
    for interface in [I_MOUSE, I_KEYBOARD] {
        let answer = ask(Message::call(CONSOLE, PROPERTIES, "GetAll", "s", Body::default().str(interface)))?;
        properties_changed(&shared, answer.args().properties()?);
    }

    let (ours, theirs) = Stream::pair()?;
    let (first, seen) = channel();
    let listener = Listener { shared: shared.clone(), on_event: on_event.clone(), converted: None, first: Some(first) };
    let screen = ours.clone();
    std::thread::Builder::new().name("display".into()).spawn(move || {
        let _ = listener.serve(&ours);
        ours.shutdown();
    })?;
    let info = theirs.share_with(process)?;
    let attached = ask(Message::call(CONSOLE, I_CONSOLE, "RegisterListener", "ay", Body::default().bytes(&info)));
    drop(theirs);
    if let Err(e) = attached.and_then(|_| seen.recv_timeout(PATIENCE).context("waiting for the first picture")) {
        screen.shutdown();
        stream.shutdown();
        return Err(e);
    }
    shared.resizable.store(true, Ordering::Relaxed);
    // Belongs to the handle rather than the connection.
    reader.get_ref().set_read_timeout(None)?;

    let writer = stream.clone();
    let (outbox, waiting) = channel();
    std::thread::Builder::new().name("display input".into()).spawn(move || deliver(writer, &waiting))?;
    let (watched, watched_screen) = (shared.clone(), screen.clone());
    std::thread::Builder::new().name("display state".into()).spawn(move || {
        let _ = watch(reader, &watched, &on_event);
        watched_screen.shutdown();
        watched.closed.store(true, Ordering::SeqCst);
        on_event(DisplayEvent::Closed);
    })?;
    let link = Bus { stream, screen, outbox, serial: AtomicU32::new(serial), held: Mutex::new(0) };
    Ok(Display { shared, detour: None, link: Box::new(link) })
}

/// Hears what QEMU says about the keyboard and the mouse until it is gone.
fn watch(mut reader: BufReader<Stream>, shared: &Shared, on_event: &OnEvent) -> io::Result<()> {
    let mut message = Message::default();
    loop {
        message.read(&mut reader)?;
        if message.kind == SIGNAL && message.interface == PROPERTIES && message.path == CONSOLE {
            let mut args = message.args();
            args.str()?;
            if properties_changed(shared, args.properties()?) {
                on_event(DisplayEvent::Pointer);
            }
        }
    }
}

/// Whether the kind of mouse changed.
fn properties_changed(shared: &Shared, list: Vec<(String, Value)>) -> bool {
    let mut other_mouse = false;
    for (name, value) in list {
        match (name.as_str(), value) {
            ("IsAbsolute", Value::Number(absolute)) => other_mouse |= shared.set_absolute(absolute != 0),
            ("Modifiers", Value::Number(lights)) => shared.set_leds(lights as u8),
            _ => {}
        }
    }
    other_mouse
}

// ---- What QEMU calls ---------------------------------------------------------------------------------

struct Listener {
    shared: Arc<Shared>,
    on_event: OnEvent,
    /// Memory whose pixels are arranged in a way that others here do not know.
    converted: Option<(Frame, Format)>,
    /// Told once that there is something to see.
    first: Option<Sender<()>>,
}

impl Listener {
    fn serve(mut self, stream: &Stream) -> io::Result<()> {
        let mut writer = stream.clone();
        sign_in(&mut writer)?;
        let mut reader = BufReader::new(stream.clone());
        let (mut message, mut serial) = (Message::default(), 0);
        loop {
            message.read(&mut reader)?;
            let (signature, body) = self.on_call(&message)?;
            if message.wants_reply() {
                serial += 1;
                writer.write_all(&Message { serial, ..Message::answer(&message, signature, body) }.encode())?;
            }
        }
    }

    fn on_call(&mut self, call: &Message) -> io::Result<(&'static str, Body)> {
        let mut args = call.args();
        match call.member.as_str() {
            "GetAll" => {
                let more: &[&str] = &[I_MAP];
                let list = (args.str()? == I_LISTENER).then_some(("Interfaces", more));
                return Ok(("a{sv}", Body::default().properties(list)));
            }
            "ScanoutMap" => {
                let memory = Mapping::new(HANDLE(args.u64()? as *mut _))?;
                let (offset, w, h, stride) = (size(&mut args)?, size(&mut args)?, size(&mut args)?, size(&mut args)?);
                let format = Format::new(args.u32()?)?;
                check_size(w, h)?;
                let frame = Frame::shared(memory, offset, w, h, stride)
                    .ok_or_else(|| wrong("the shared memory is smaller than the screen"))?;
                if format.is_ours() {
                    self.converted = None;
                    self.show(frame);
                } else {
                    let mut own = Frame::blank(w, h);
                    format.convert_from(&frame, &mut own, &Area { x: 0, y: 0, w, h });
                    self.converted = Some((frame, format));
                    self.show(own);
                }
            }
            "UpdateMap" => {
                let area = area(&mut args)?;
                let changed = {
                    let mut frame = self.shared.frame.lock().unwrap();
                    let area = clip(area, &frame);
                    if let (Some((from, format)), Some(area)) = (&self.converted, &area) {
                        format.convert_from(from, &mut frame, area);
                    }
                    area
                };
                self.changed(changed);
            }
            "Scanout" => {
                let (w, h, stride) = (size(&mut args)?, size(&mut args)?, size(&mut args)?);
                let format = Format::new(args.u32()?)?;
                check_size(w, h)?;
                self.converted = None;
                let mut frame = Frame::blank(w, h);
                format.convert_bytes(args.bytes()?, stride, &mut frame, &Area { x: 0, y: 0, w, h })?;
                self.show(frame);
            }
            "Update" => {
                let area = area(&mut args)?;
                let (stride, format) = (size(&mut args)?, Format::new(args.u32()?)?);
                {
                    let mut frame = self.shared.frame.lock().unwrap();
                    if clip(area, &frame) != Some(area) {
                        return Err(wrong("a change lies outside the screen"));
                    }
                    format.convert_bytes(args.bytes()?, stride, &mut frame, &area)?;
                }
                self.changed(Some(area));
            }
            "Disable" => {
                self.converted = None;
                let (w, h) = {
                    let frame = self.shared.frame.lock().unwrap();
                    (frame.width, frame.height)
                };
                self.show(Frame::blank(w, h));
            }
            "MouseSet" => {
                let (x, y, on) = (args.i32()?, args.i32()?, args.i32()? != 0);
                let before = self.shared.spot.lock().unwrap().replace((x, y, on));
                if before.is_none_or(|b| b.2 != on) {
                    (self.on_event)(DisplayEvent::Cursor);
                } else if !self.shared.absolute.load(Ordering::Relaxed) {
                    // Whoever draws the pointer has to draw it elsewhere.
                    (self.on_event)(DisplayEvent::Updated);
                }
            }
            "CursorDefine" => {
                let (w, h, hot_x, hot_y) = (size(&mut args)?, size(&mut args)?, size(&mut args)?, size(&mut args)?);
                let bytes = args.bytes()?;
                if w > 1024 || h > 1024 || bytes.len() != w * h * 4 {
                    return Err(wrong("the pointer has an impossible size"));
                }
                let pixels = bytes.as_chunks().0.iter().map(|b| u32::from_le_bytes(*b)).collect();
                let shape = CursorShape { width: w, height: h, hot_x, hot_y, pixels };
                let mut cursor = self.shared.cursor.lock().unwrap();
                // Guests like to say the same thing over and over.
                if cursor.as_deref() != Some(&shape) {
                    *cursor = Some(Arc::new(shape));
                    drop(cursor);
                    (self.on_event)(DisplayEvent::Cursor);
                }
            }
            _ => {}
        }
        Ok(("", Body::default()))
    }

    fn show(&mut self, frame: Frame) {
        let all = Area { x: 0, y: 0, w: frame.width, h: frame.height };
        let resized = {
            let mut current = self.shared.frame.lock().unwrap();
            let resized = (current.width, current.height) != (frame.width, frame.height);
            *current = frame;
            if resized {
                *self.shared.dirty.lock().unwrap() = None;
            }
            resized
        };
        if let Some(first) = self.first.take() {
            let _ = first.send(());
        }
        if resized {
            (self.on_event)(DisplayEvent::Resized);
        }
        self.changed(Some(all));
    }

    fn changed(&self, area: Option<Area>) {
        let Some(area) = area else { return };
        // Nobody asks what changed on a hidden screen, so its preview hears about everything.
        if self.shared.mark(area) || !self.shared.viewers.lock().unwrap().window {
            (self.on_event)(DisplayEvent::Updated);
        }
    }
}

fn wrong(message: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

fn size(args: &mut Args) -> io::Result<usize> {
    Ok(args.u32()? as usize)
}

fn check_size(w: usize, h: usize) -> io::Result<()> {
    let fine = |v| (1..=MAX_DIMENSION).contains(&v);
    if fine(w) && fine(h) { Ok(()) } else { Err(wrong("the guest display has an impossible size")) }
}

fn area(args: &mut Args) -> io::Result<Area> {
    Ok(Area { x: size(args)?, y: size(args)?, w: size(args)?, h: size(args)? })
}

/// The part of a change that is on the screen, which may just have become smaller.
fn clip(a: Area, frame: &Frame) -> Option<Area> {
    let (w, h) = (frame.width.checked_sub(a.x)?.min(a.w), frame.height.checked_sub(a.y)?.min(a.h));
    (w > 0 && h > 0).then_some(Area { w, h, ..a })
}

/// How a pixel is put together, from the codes of the Pixman library.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Format {
    bytes: usize,
    /// Position and width of red, green and blue.
    parts: [(u32, u32); 3],
}

impl Format {
    fn new(code: u32) -> io::Result<Self> {
        let unknown = || wrong("the guest arranges its pixels in an unknown way");
        let bits = code >> 24;
        let [r, g, b] = [8, 4, 0].map(|shift| (code >> shift) & 15);
        if !matches!(bits, 16 | 24 | 32) || [r, g, b].iter().any(|part| !(1..=8).contains(part)) || r + g + b > bits {
            return Err(unknown());
        }
        let (red, green, blue) = match (code >> 16) & 0xFF {
            // Named from the top bit down: ARGB, ABGR, BGRA and RGBA.
            2 => (g + b, b, 0),
            3 => (0, r, r + g),
            8 => (bits - b - g - r, bits - b - g, bits - b),
            9 => (bits - r, bits - r - g, bits - r - g - b),
            _ => return Err(unknown()),
        };
        Ok(Self { bytes: bits as usize / 8, parts: [(red, r), (green, g), (blue, b)] })
    }

    fn is_ours(&self) -> bool {
        self.bytes == 4 && self.parts == [(16, 8), (8, 8), (0, 8)]
    }

    fn convert(&self, pixel: u32) -> u32 {
        self.parts.iter().fold(0, |all, (at, width)| {
            let most = (1 << width) - 1;
            all << 8 | (((pixel >> at) & most) * 255 / most)
        })
    }

    fn swapped(&self) -> bool {
        self.bytes == 4 && self.parts == [(0, 8), (8, 8), (16, 8)]
    }

    fn convert_from(&self, from: &Frame, to: &mut Frame, area: &Area) {
        if !from.contains(area) || !to.contains(area) {
            return;
        }
        let (stride, source) = (to.stride, from.read(area));
        let target = to.own();
        for (y, row) in source.chunks_exact(area.w).enumerate() {
            let start = (area.y + y) * stride + area.x;
            let pixels = target[start..start + area.w].iter_mut().zip(row);
            if self.swapped() {
                pixels.for_each(|(t, s)| *t = s.swap_bytes() >> 8);
            } else {
                pixels.for_each(|(t, s)| *t = self.convert(*s));
            }
        }
    }

    /// `bytes` holds just the area, in rows of `stride` bytes.
    fn convert_bytes(&self, bytes: &[u8], stride: usize, to: &mut Frame, area: &Area) -> io::Result<()> {
        let row_length = area.w * self.bytes;
        if stride < row_length || (area.h - 1) * stride + row_length > bytes.len() {
            return Err(wrong("a change comes with too few pixels"));
        }
        let width = to.stride;
        let target = to.own();
        for (y, row) in bytes.chunks(stride).take(area.h).enumerate() {
            let start = (area.y + y) * width + area.x;
            let target = &mut target[start..start + area.w];
            if self.is_ours() {
                target.iter_mut().zip(row.as_chunks().0).for_each(|(t, s)| *t = u32::from_le_bytes(*s));
            } else if self.swapped() {
                target.iter_mut().zip(row.as_chunks().0).for_each(|(t, s)| *t = u32::from_be_bytes(*s) >> 8);
            } else if self.bytes == 2 && self.parts == [(11, 5), (5, 6), (0, 5)] {
                for (t, s) in target.iter_mut().zip(row.as_chunks().0) {
                    let pixel = u32::from(u16::from_le_bytes(*s));
                    let red = (pixel >> 11) * 255 / 31;
                    let green = ((pixel >> 5) & 63) * 255 / 63;
                    let blue = (pixel & 31) * 255 / 31;
                    *t = red << 16 | green << 8 | blue;
                }
            } else {
                for (t, s) in target.iter_mut().zip(row.chunks_exact(self.bytes)) {
                    let mut pixel = [0u8; 4];
                    pixel[..self.bytes].copy_from_slice(s);
                    *t = self.convert(u32::from_le_bytes(pixel));
                }
            }
        }
        Ok(())
    }
}

// ---- What we call ------------------------------------------------------------------------------------

/// Fixed-size little-endian D-Bus input calls differ only in serial and payload.
/// Build their headers once with the ordinary encoder.
struct InputCall<const N: usize>(Vec<u8>);

impl<const N: usize> InputCall<N> {
    fn new(interface: &str, member: &str, signature: &str) -> Self {
        assert_eq!(signature.len(), N);
        assert!(signature.bytes().all(|b| matches!(b, b'u' | b'i')));
        let body = (0..N).fold(Body::default(), |body, _| body.u32(0));
        Self(Message::post(CONSOLE, interface, member, signature, body).encode())
    }

    fn encode(&self, serial: u32, values: [u32; N]) -> Vec<u8> {
        let mut bytes = self.0.clone();
        bytes[8..12].copy_from_slice(&serial.to_le_bytes());
        let start = bytes.len() - 4 * N;
        for (part, value) in bytes[start..].as_chunks_mut::<4>().0.iter_mut().zip(values) {
            *part = value.to_le_bytes();
        }
        bytes
    }
}

static POSITION: LazyLock<InputCall<2>> = LazyLock::new(|| InputCall::new(I_MOUSE, "SetAbsPosition", "uu"));
static MOTION: LazyLock<InputCall<2>> = LazyLock::new(|| InputCall::new(I_MOUSE, "RelMotion", "ii"));
static BUTTON_DOWN: LazyLock<InputCall<1>> = LazyLock::new(|| InputCall::new(I_MOUSE, "Press", "u"));
static BUTTON_UP: LazyLock<InputCall<1>> = LazyLock::new(|| InputCall::new(I_MOUSE, "Release", "u"));
static KEY_DOWN: LazyLock<InputCall<1>> = LazyLock::new(|| InputCall::new(I_KEYBOARD, "Press", "u"));
static KEY_UP: LazyLock<InputCall<1>> = LazyLock::new(|| InputCall::new(I_KEYBOARD, "Release", "u"));

struct Bus {
    stream: Stream,
    screen: Stream,
    outbox: Outbox,
    serial: AtomicU32,
    held: Mutex<u8>,
}

impl Bus {
    fn next_serial(&self) -> u32 {
        self.serial.fetch_add(1, Ordering::Relaxed).wrapping_add(1).max(1)
    }

    fn send(&self, message: Vec<u8>) {
        let _ = self.outbox.send(Outgoing::Other(message));
    }

    /// Sends a move, then the buttons that changed.
    fn mouse(&self, buttons: u8, moved: Option<Vec<u8>>) {
        let mut held = self.held.lock().unwrap();
        let changed = *held ^ buttons;
        *held = buttons;
        if changed == 0 {
            if let Some(moved) = moved {
                let _ = self.outbox.send(Outgoing::Position(buttons, moved));
            }
            return;
        }
        let mut all = moved.unwrap_or_default();
        for (number, bit) in (0..).zip(BUTTONS) {
            if changed & bit != 0 {
                let call = if buttons & bit != 0 { &BUTTON_DOWN } else { &BUTTON_UP };
                all.extend(call.encode(self.next_serial(), [number]));
            }
        }
        self.send(all);
    }
}

impl Link for Bus {
    fn key(&self, scancode: u8, extended: bool, down: bool) {
        let code = if extended { scancode as u32 | 0x80 } else { scancode as u32 };
        let call = if down { &KEY_DOWN } else { &KEY_UP };
        let _ = self.outbox.send(Outgoing::Key(call.encode(self.next_serial(), [code])));
    }

    fn pointer(&self, x: usize, y: usize, buttons: u8) {
        self.mouse(buttons, Some(POSITION.encode(self.next_serial(), [x as u32, y as u32])));
    }

    fn motion(&self, dx: i32, dy: i32, buttons: u8) {
        if (dx, dy) != (0, 0) {
            // Every step counts, unlike positions.
            self.send(MOTION.encode(self.next_serial(), [dx as u32, dy as u32]));
        }
        self.mouse(buttons, None);
    }

    fn request_size(&self, width: usize, height: usize, dpi: u32) {
        // The physical size lets the guest choose a scale that suits it.
        let mm = |pixels: usize| (pixels as f64 * 25.4 / dpi.max(1) as f64).round() as u16;
        let body = Body::default().u16(mm(width)).u16(mm(height)).i32(0).i32(0).u32(width as u32).u32(height as u32);
        let call = Message::post(CONSOLE, I_CONSOLE, "SetUIInfo", "qqiiuu", body);
        self.send(Message { serial: self.next_serial(), ..call }.encode());
    }

    /// Timings for screens are made of characters, which are this wide.
    fn width_step(&self) -> usize {
        8
    }

    fn has_side_buttons(&self) -> bool {
        true
    }

    fn close(&self) {
        self.stream.shutdown();
        self.screen.shutdown();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn listener() -> (Listener, Arc<Mutex<Vec<DisplayEvent>>>) {
        let events = Arc::new(Mutex::new(Vec::new()));
        let heard = events.clone();
        let on_event: OnEvent = Arc::new(move |event| heard.lock().unwrap().push(event));
        let shared = Arc::new(Shared::new(Frame::blank(1, 1)));
        (Listener { shared, on_event, converted: None, first: None }, events)
    }

    fn call(l: &mut Listener, member: &str, body: Body) -> io::Result<()> {
        l.on_call(&Message::call("/x", I_LISTENER, member, "", body)).map(|_| ())
    }

    #[test]
    fn pictures_sent_as_bytes() {
        let (mut l, events) = listener();
        let pixels: Vec<u8> = [0xFF11_2233u32, 0x44_5566, 0, 1].iter().flat_map(|p| p.to_le_bytes()).collect();
        let whole = Body::default().u32(2).u32(2).u32(8).u32(0x2002_0888).bytes(&pixels);
        call(&mut l, "Scanout", whole).unwrap();
        assert_eq!(l.shared.frame.lock().unwrap().read(&Area { x: 0, y: 0, w: 2, h: 1 }), [0xFF11_2233, 0x44_5566]);
        // One pixel of 16 bits: pure green.
        let part = Body::default().i32(1).i32(1).i32(1).i32(1).u32(2).u32(0x1002_0565).bytes(&0x07E0u16.to_le_bytes());
        call(&mut l, "Update", part).unwrap();
        assert_eq!(l.shared.frame.lock().unwrap().read(&Area { x: 1, y: 1, w: 1, h: 1 }), [0xFF00]);
        // The second change has not been picked up yet, so there is no need to hear about it.
        assert_eq!(*events.lock().unwrap(), [DisplayEvent::Resized, DisplayEvent::Updated]);
        let outside = Body::default().i32(2).i32(0).i32(1).i32(1).u32(4).u32(0x2002_0888).bytes(&[0; 4]);
        assert!(call(&mut l, "Update", outside).is_err());
        let short = Body::default().u32(2).u32(2).u32(8).u32(0x2002_0888).bytes(&[0; 12]);
        assert!(call(&mut l, "Scanout", short).is_err());
    }

    #[test]
    fn input_matches_dbus_encoder() {
        let serial = 0x1234_5678;
        let reference = |interface, member, signature, body| {
            Message { serial, ..Message::post(CONSOLE, interface, member, signature, body) }.encode()
        };
        for (call, interface, member) in [
            (&KEY_DOWN, I_KEYBOARD, "Press"),
            (&KEY_UP, I_KEYBOARD, "Release"),
            (&BUTTON_DOWN, I_MOUSE, "Press"),
            (&BUTTON_UP, I_MOUSE, "Release"),
        ] {
            assert_eq!(call.encode(serial, [193]), reference(interface, member, "u", Body::default().u32(193)));
        }
        assert_eq!(
            POSITION.encode(serial, [300, 451]),
            reference(I_MOUSE, "SetAbsPosition", "uu", Body::default().u32(300).u32(451))
        );
        assert_eq!(
            MOTION.encode(serial, [u32::MAX, 28]),
            reference(I_MOUSE, "RelMotion", "ii", Body::default().i32(-1).i32(28))
        );
    }

    #[test]
    fn converted_rows_match_scalar_with_padding() {
        for code in [0x1002_0565, 0x2003_8888] {
            let format = Format::new(code).unwrap();
            let area = Area { x: 1, y: 1, w: 256, h: 256 };
            let stride = 256 * format.bytes + 3;
            let mut bytes = vec![0; stride * 256];
            let mut expected = Vec::new();
            for n in 0..=65535u32 {
                let pixel = if format.bytes == 2 { n } else { n | (!n << 16) };
                let start = n as usize / 256 * stride + n as usize % 256 * format.bytes;
                bytes[start..start + format.bytes].copy_from_slice(&pixel.to_le_bytes()[..format.bytes]);
                expected.push(format.convert(pixel));
            }
            let mut frame = Frame::blank(258, 258);
            format.convert_bytes(&bytes, stride, &mut frame, &area).unwrap();
            assert_eq!(frame.read(&area), expected);
        }
    }

    #[test]
    fn pixel_formats() {
        let color = |code: u32, pixel: u32| Format::new(code).unwrap().convert(pixel);
        assert!(Format::new(0x2002_0888).unwrap().is_ours() && Format::new(0x2002_8888).unwrap().is_ours());
        assert_eq!(color(0x2003_0888, 0x0011_2233), 0x33_2211, "x8b8g8r8");
        assert_eq!(color(0x2008_0888, 0x1122_3344), 0x33_2211, "b8g8r8x8");
        assert_eq!(color(0x2009_0888, 0x1122_3344), 0x11_2233, "r8g8b8x8");
        assert_eq!(color(0x1002_0565, 0xF81F), 0xFF_00FF, "r5g6b5");
        assert_eq!(color(0x1002_0555, 0x7C00), 0xFF_0000, "x1r5g5b5");
        assert!(Format::new(0x0801_0000).is_err() && Format::new(0).is_err());
    }

    #[test]
    fn pointer_shapes_and_visibility() {
        let (mut l, events) = listener();
        let shape = || Body::default().i32(1).i32(1).i32(0).i32(0).bytes(&[1, 2, 3, 4]);
        (0..2).for_each(|_| call(&mut l, "CursorDefine", shape()).unwrap());
        for (x, on) in [(1, 1), (2, 1), (2, 0)] {
            call(&mut l, "MouseSet", Body::default().i32(x).i32(5).i32(on)).unwrap();
        }
        assert_eq!(*events.lock().unwrap(), [DisplayEvent::Cursor; 3]);
        assert_eq!(l.shared.cursor.lock().unwrap().as_ref().unwrap().pixels, [0x0403_0201]);
        l.shared.set_absolute(false);
        call(&mut l, "MouseSet", Body::default().i32(9).i32(5).i32(0)).unwrap();
        assert_eq!(events.lock().unwrap().last(), Some(&DisplayEvent::Updated));
    }

    #[test]
    #[ignore = "local input and display throughput measurements"]
    fn console_throughput() {
        use std::time::Instant;
        let (outbox, sent) = channel();
        let (stream, screen) = Stream::pair().unwrap();
        let bus = Bus { stream, screen, outbox, serial: AtomicU32::new(0), held: Mutex::new(0) };
        for test in ["pointer", "key", "rgb565", "bgrx", "native"] {
            let mut times = Vec::new();
            let (w, h) = (1280, 800);
            let area = Area { x: 0, y: 0, w, h };
            let format = Format::new(match test {
                "rgb565" => 0x1002_0565,
                "bgrx" => 0x2003_0888,
                _ => 0x2002_0888,
            })
            .unwrap();
            let bytes: Vec<_> = (0..w * h * format.bytes).map(|i| i as u8).collect();
            let mut frame = Frame::blank(w, h);
            for _ in 0..21 {
                let start = Instant::now();
                if test == "pointer" || test == "key" {
                    for n in 0..10000 {
                        if test == "pointer" {
                            bus.pointer(n % w, n % h, 0);
                        } else {
                            bus.key(30, false, n % 2 == 0);
                        }
                        std::hint::black_box(sent.try_recv().unwrap());
                    }
                } else {
                    format.convert_bytes(std::hint::black_box(&bytes), w * format.bytes, &mut frame, &area).unwrap();
                    std::hint::black_box(&frame);
                }
                times.push(start.elapsed().as_nanos());
            }
            times.sort_unstable();
            println!("BENCH {test} median {} ns", times[10]);
        }
    }

    #[test]
    fn buttons_are_pressed_once() {
        let (outbox, sent) = channel();
        let (stream, screen) = Stream::pair().unwrap();
        let bus = Bus { stream, screen, outbox, serial: AtomicU32::new(0), held: Mutex::new(0) };
        bus.pointer(3, 4, 0);
        bus.pointer(5, 6, button::LEFT | button::EXTRA);
        bus.motion(0, 0, button::EXTRA);
        bus.motion(-1, 2, button::EXTRA);
        let mut calls = Vec::new();
        for message in sent.try_iter() {
            let (Outgoing::Position(_, bytes) | Outgoing::Other(bytes) | Outgoing::Key(bytes)) = message;
            let mut rest = bytes.as_slice();
            while !rest.is_empty() {
                let mut m = Message::default();
                m.read(&mut rest).unwrap();
                calls.push((m.member.clone(), m.args().i32().unwrap()));
            }
        }
        // The last motion changed no button, so nothing follows it.
        let expected = [
            ("SetAbsPosition", 3),
            ("SetAbsPosition", 5),
            ("Press", 0),
            ("Press", 6),
            ("Release", 0),
            ("RelMotion", -1),
        ];
        assert_eq!(calls, expected.map(|(name, first)| (name.to_owned(), first)));
    }
}
