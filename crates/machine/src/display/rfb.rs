//! Client for QEMU's built-in VNC server, and for the TigerVNC of a desktop. Speaks RFB 3.8 with the extensions that make
//! a console feel local: raw scancodes (independent of host and guest keyboard layouts), relative pointer motion, guest
//! cursor shapes and guest resizing.

use std::io::{self, BufReader, Read, Write};
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::sync::mpsc::channel;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};

use super::{
    Area, CursorShape, Display, DisplayEvent, Frame, Link, MAX_DIMENSION, OnEvent, Outbox, Outgoing, Shared, clipboard,
    deliver,
};
use crate::net::Stream;

const ENC_RAW: i32 = 0;
const ENC_COPY_RECT: i32 = 1;
const ENC_DESKTOP_SIZE: i32 = -223;
const ENC_RICH_CURSOR: i32 = -239;
const ENC_POINTER_MODE: i32 = -257;
const ENC_EXTENDED_KEY: i32 = -258;
const ENC_LED_STATE: i32 = -261;
const ENC_EXTENDED_DESKTOP_SIZE: i32 = -308;
const ENC_ALPHA_CURSOR: i32 = -314;
const ENC_CLIPBOARD: i32 = 0xC0A1_E5CE_u32 as i32;

/// How often a console nobody is looking at is refreshed; enough for a live thumbnail.
const HIDDEN_REFRESH: Duration = Duration::from_secs(2);
/// The server looks for changes less and less often while there are none, in the end only every 3 seconds, and
/// starts over when it hears something from the client.
const NUDGE: Duration = Duration::from_millis(500);
/// Offers an empty text for the clipboard, which nothing in our virtual machines takes.
const NOTHING: [u8; 8] = [6, 0, 0, 0, 0, 0, 0, 0];

/// Whose server it is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Peer {
    Machine,
    Desktop,
}

struct Vnc {
    stream: Stream,
    outbox: Outbox,
    peer: Peer,
}

pub fn connect(path: &Path, peer: Peer, on_event: OnEvent) -> Result<Display> {
    let mut stream = Stream::connect(path).context("connecting to the display")?;
    stream.set_read_timeout(Some(Duration::from_secs(10)))?;
    let (width, height) = handshake(&mut stream, peer)?;
    stream.set_read_timeout(None)?;

    let shared = Arc::new(Shared::new(Frame::blank(width, height)));
    let reader = BufReader::with_capacity(256 << 10, stream.clone());
    let writer = stream.clone();
    let (outbox, waiting) = channel();
    std::thread::Builder::new().name("display input".into()).spawn(move || deliver(writer, &waiting))?;
    let answers = outbox.clone();
    let answer = move |message| {
        let _ = answers.send(Outgoing::Other(message));
    };
    answer(update_request(false, width, height).into());
    // A desktop tells about changes when they happen, and would take an empty text for one.
    if peer == Peer::Machine {
        let (watched, nudges) = (shared.clone(), outbox.clone());
        std::thread::Builder::new().name("display nudge".into()).spawn(move || keep_awake(&watched, &nudges))?;
    }

    let thread_shared = shared.clone();
    std::thread::Builder::new().name("display".into()).spawn(move || {
        let _ = pump(reader, &thread_shared, peer, &answer, &*on_event);
        thread_shared.closed.store(true, Ordering::SeqCst);
        on_event(DisplayEvent::Closed);
    })?;
    Ok(Display { shared, detour: None, link: Box::new(Vnc { stream, outbox, peer }) })
}

impl Vnc {
    fn send(&self, message: Vec<u8>) {
        let _ = self.outbox.send(Outgoing::Other(message));
    }
}

impl Link for Vnc {
    fn key(&self, scancode: u8, extended: bool, down: bool) {
        let code = if extended { scancode as u32 | 0x80 } else { scancode as u32 };
        let mut m = vec![255u8, 0];
        m.extend_from_slice(&(down as u16).to_be_bytes());
        m.extend_from_slice(&0u32.to_be_bytes());
        m.extend_from_slice(&code.to_be_bytes());
        let _ = self.outbox.send(match self.peer {
            Peer::Machine => Outgoing::Key(m),
            Peer::Desktop => Outgoing::Other(m),
        });
    }

    fn symbol(&self, symbol: u32, down: bool) {
        if self.peer == Peer::Desktop {
            self.send([&[4, down as u8, 0, 0], &symbol.to_be_bytes()[..]].concat());
        }
    }

    fn tell(&self, word: &clipboard::Word) {
        if self.peer == Peer::Desktop {
            self.send(clipboard::message(word));
        }
    }

    fn pointer(&self, x: usize, y: usize, buttons: u8) {
        let at = |v: usize| v.min(u16::MAX as usize) as u16;
        let _ = self.outbox.send(Outgoing::Position(buttons, pointer_message(at(x), at(y), buttons).into()));
    }

    fn motion(&self, dx: i32, dy: i32, buttons: u8) {
        let encode = |d: i32| (0x7FFF + d.clamp(-0x7FFF, 0x7FFF)) as u16;
        self.send(pointer_message(encode(dx), encode(dy), buttons).into());
    }

    fn request_size(&self, width: usize, height: usize, _: u32) {
        let (w, h) = ((width as u16).to_be_bytes(), (height as u16).to_be_bytes());
        let mut m = vec![251, 0, w[0], w[1], h[0], h[1], 1, 0];
        m.extend_from_slice(&[0; 8]);
        m.extend_from_slice(&[w[0], w[1], h[0], h[1]]);
        m.extend_from_slice(&[0; 4]);
        self.send(m);
    }

    /// QEMU's server works in blocks of this size.
    fn width_step(&self) -> usize {
        match self.peer {
            Peer::Machine => 16,
            Peer::Desktop => 1,
        }
    }

    /// The protocol has no words for them.
    fn has_side_buttons(&self) -> bool {
        false
    }

    fn close(&self) {
        self.stream.shutdown();
    }
}

fn pointer_message(x: u16, y: u16, buttons: u8) -> [u8; 6] {
    let ([x0, x1], [y0, y1]) = (x.to_be_bytes(), y.to_be_bytes());
    [5, buttons, x0, x1, y0, y1]
}

fn update_request(incremental: bool, width: usize, height: usize) -> [u8; 10] {
    let (w, h) = ((width as u16).to_be_bytes(), (height as u16).to_be_bytes());
    [3, incremental as u8, 0, 0, 0, 0, w[0], w[1], h[0], h[1]]
}

fn handshake(s: &mut Stream, peer: Peer) -> Result<(usize, usize)> {
    let mut version = [0u8; 12];
    s.read_exact(&mut version).context("the display did not answer")?;
    if !version.starts_with(b"RFB 003.") {
        bail!("the display server speaks an unknown protocol");
    }
    s.write_all(b"RFB 003.008\n")?;
    let count = read_u8(s)?;
    let mut types = vec![0u8; count as usize];
    s.read_exact(&mut types)?;
    if !types.contains(&1) {
        bail!("the display server refused the connection");
    }
    s.write_all(&[1])?;
    if read_u32(s)? != 0 {
        bail!("the display server refused the connection");
    }
    s.write_all(&[1])?;

    let (width, height) = (read_u16(s)? as usize, read_u16(s)? as usize);
    let mut format = [0u8; 16];
    s.read_exact(&mut format)?;
    let name_length = read_u32(s)?;
    discard(s, name_length as u64)?;

    // 32 bits per pixel, little endian, blue in the low byte.
    s.write_all(&[0, 0, 0, 0, 32, 24, 0, 1, 0, 255, 0, 255, 0, 255, 16, 8, 0, 0, 0, 0])?;
    let encodings = [
        ENC_COPY_RECT,
        ENC_RAW,
        ENC_EXTENDED_DESKTOP_SIZE,
        ENC_DESKTOP_SIZE,
        ENC_ALPHA_CURSOR,
        ENC_RICH_CURSOR,
        match peer {
            Peer::Machine => ENC_POINTER_MODE,
            Peer::Desktop => ENC_CLIPBOARD,
        },
        ENC_EXTENDED_KEY,
        ENC_LED_STATE,
    ];
    let mut m = vec![2u8, 0];
    m.extend_from_slice(&(encodings.len() as u16).to_be_bytes());
    encodings.iter().for_each(|e| m.extend_from_slice(&e.to_be_bytes()));
    s.write_all(&m)?;
    Ok((width, height))
}

fn pump(
    mut r: impl Read,
    shared: &Shared,
    peer: Peer,
    answer: &impl Fn(Vec<u8>),
    on_event: &(dyn Fn(DisplayEvent) + Send + Sync),
) -> io::Result<()> {
    let mut scratch = Vec::new();
    loop {
        match read_u8(&mut r)? {
            0 => {
                discard(&mut r, 1)?;
                let rects = read_u16(&mut r)?;
                let events = read_update(&mut r, rects, shared, peer, &mut scratch)?;
                events.into_iter().for_each(on_event);
                wait_until_wanted(shared);
                let (w, h) = {
                    let frame = shared.frame.lock().unwrap();
                    (frame.width, frame.height)
                };
                answer(update_request(true, w, h).into());
            }
            1 => {
                discard(&mut r, 3)?;
                let colours = read_u16(&mut r)?;
                discard(&mut r, colours as u64 * 6)?;
            }
            2 => {}
            3 => {
                discard(&mut r, 3)?;
                let length = read_u32(&mut r)? as i32;
                if peer == Peer::Machine || length >= 0 || length.unsigned_abs() as usize > clipboard::MOST * 2 {
                    discard(&mut r, length.unsigned_abs() as u64)?;
                    continue;
                }
                fill(&mut r, &mut scratch, length.unsigned_abs() as usize)?;
                match clipboard::read(&scratch) {
                    Some(clipboard::Word::Hello) => answer(clipboard::message(&clipboard::Word::Hello)),
                    // It is taken at once, because the program that has it may be gone later.
                    Some(clipboard::Word::Has(true)) => answer(clipboard::message(&clipboard::Word::Asks)),
                    Some(clipboard::Word::Has(false)) | None => {}
                    Some(clipboard::Word::Asks) => {
                        shared.is_asked.store(true, Ordering::SeqCst);
                        on_event(DisplayEvent::Clipboard);
                    }
                    Some(clipboard::Word::Text(text)) => {
                        *shared.copied.lock().unwrap() = Some(text);
                        on_event(DisplayEvent::Clipboard);
                    }
                }
            }
            other => return Err(protocol_error(format!("unexpected display message {other}"))),
        }
    }
}

// QEMU backs off after even one unchanged scan. A 20 Hz animation regularly misses
// a 30 ms scan, so keep the normal scan cadence briefly after each real change.
fn nudge_delay(visible: bool, idle: Duration) -> Duration {
    if !visible {
        HIDDEN_REFRESH
    } else if idle < Duration::from_millis(180) {
        Duration::from_millis(30)
    } else {
        NUDGE
    }
}

fn keep_awake(shared: &Shared, outbox: &Outbox) {
    let mut updates = 0;
    let mut last_change = None;
    while !shared.closed.load(Ordering::SeqCst) {
        let viewers = shared.viewers.lock().unwrap();
        let current = shared.updates.load(Ordering::Relaxed);
        if current != updates {
            last_change = Some(Instant::now());
            updates = current;
        }
        let pause = nudge_delay(viewers.any(), last_change.map_or(NUDGE, |t| t.elapsed()));
        let (viewers, _) = shared.visibility.wait_timeout(viewers, pause).unwrap();
        if viewers.any() {
            let _ = outbox.send(Outgoing::Other(NOTHING.into()));
        }
    }
}

fn wait_until_wanted(shared: &Shared) {
    let viewers = shared.viewers.lock().unwrap();
    if !viewers.any() {
        let _ = shared.visibility.wait_timeout_while(viewers, HIDDEN_REFRESH, |v| !v.any());
    }
}

fn read_update(
    r: &mut impl Read,
    rects: u16,
    shared: &Shared,
    peer: Peer,
    scratch: &mut Vec<u8>,
) -> io::Result<Vec<DisplayEvent>> {
    let mut events = Vec::new();
    let mut dirty: Option<Area> = None;
    for _ in 0..rects {
        let area = Area {
            x: read_u16(r)? as usize,
            y: read_u16(r)? as usize,
            w: read_u16(r)? as usize,
            h: read_u16(r)? as usize,
        };
        match read_u32(r)? as i32 {
            ENC_RAW => {
                fill(r, scratch, area.w * area.h * 4)?;
                let mut frame = shared.frame.lock().unwrap();
                if !frame.contains(&area) {
                    return Err(protocol_error("display update lies outside the screen"));
                }
                if area.w > 0 {
                    blit(&mut frame, &area, scratch);
                }
                dirty = Some(dirty.map_or(area, |d| d.union(area)));
            }
            ENC_COPY_RECT => {
                let (x, y) = (read_u16(r)? as usize, read_u16(r)? as usize);
                let mut frame = shared.frame.lock().unwrap();
                if !frame.contains(&area) || !frame.contains(&Area { x, y, ..area }) {
                    return Err(protocol_error("display update lies outside the screen"));
                }
                copy(&mut frame, x, y, &area);
                dirty = Some(dirty.map_or(area, |d| d.union(area)));
            }
            encoding @ (ENC_DESKTOP_SIZE | ENC_EXTENDED_DESKTOP_SIZE) => {
                if encoding == ENC_EXTENDED_DESKTOP_SIZE {
                    let screens = read_u8(r)?;
                    discard(r, 3 + screens as u64 * 16)?;
                    shared.resizable.store(true, Ordering::Relaxed);
                    // Reason 1 with a status is the answer to our own request; failures change nothing.
                    if area.x == 1 && area.y != 0 {
                        continue;
                    }
                }
                if area.w > MAX_DIMENSION || area.h > MAX_DIMENSION {
                    return Err(protocol_error("the guest display is too large"));
                }
                let mut frame = shared.frame.lock().unwrap();
                if (frame.width, frame.height) != (area.w, area.h) {
                    *frame = Frame::blank(area.w, area.h);
                    dirty = None;
                    *shared.dirty.lock().unwrap() = None;
                    events.push(DisplayEvent::Resized);
                }
            }
            ENC_ALPHA_CURSOR => {
                discard(r, 4)?;
                fill(r, scratch, area.w * area.h * 4)?;
                // They do not agree about the order of the colours.
                let colour = |&[a, b, c, alpha]: &[u8; 4]| match peer {
                    Peer::Machine => u32::from_le_bytes([a, b, c, alpha]),
                    Peer::Desktop => u32::from_le_bytes([c, b, a, alpha]),
                };
                let pixels = scratch.as_chunks().0.iter().map(colour).collect();
                set_cursor(shared, &area, pixels);
                events.push(DisplayEvent::Cursor);
            }
            ENC_RICH_CURSOR => {
                let stride = area.w.div_ceil(8);
                fill(r, scratch, area.w * area.h * 4 + stride * area.h)?;
                let (colours, mask) = scratch.split_at(area.w * area.h * 4);
                let pixels = colours
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .enumerate()
                    .map(|(i, b)| {
                        let (x, y) = (i % area.w, i / area.w);
                        let opaque = mask[y * stride + x / 8] & (0x80 >> (x % 8)) != 0;
                        if opaque { u32::from_le_bytes([b[0], b[1], b[2], 255]) } else { 0 }
                    })
                    .collect();
                set_cursor(shared, &area, pixels);
                events.push(DisplayEvent::Cursor);
            }
            ENC_POINTER_MODE => {
                if shared.set_absolute(area.x != 0) {
                    events.push(DisplayEvent::Pointer);
                }
            }
            ENC_EXTENDED_KEY => {}
            ENC_LED_STATE => shared.set_leds(read_u8(r)?),
            other => return Err(protocol_error(format!("unexpected display encoding {other}"))),
        }
    }
    if let Some(area) = dirty {
        shared.mark(area);
        events.push(DisplayEvent::Updated);
    }
    Ok(events)
}

fn blit(frame: &mut Frame, r: &Area, bytes: &[u8]) {
    let stride = frame.stride;
    let pixels = frame.own();
    for (row, line) in bytes.chunks_exact(r.w * 4).enumerate() {
        let start = (r.y + row) * stride + r.x;
        for (pixel, b) in pixels[start..start + r.w].iter_mut().zip(line.as_chunks::<4>().0) {
            *pixel = u32::from_le_bytes([b[0], b[1], b[2], 0]);
        }
    }
}

fn copy(frame: &mut Frame, from_x: usize, from_y: usize, to: &Area) {
    let stride = frame.stride;
    let pixels = frame.own();
    let mut row_copy = |row: usize| {
        let source = (from_y + row) * stride + from_x;
        let target = (to.y + row) * stride + to.x;
        pixels.copy_within(source..source + to.w, target);
    };
    if from_y < to.y { (0..to.h).rev().for_each(&mut row_copy) } else { (0..to.h).for_each(&mut row_copy) }
}

fn set_cursor(shared: &Shared, area: &Area, pixels: Vec<u32>) {
    let shape = CursorShape { width: area.w, height: area.h, hot_x: area.x, hot_y: area.y, pixels };
    *shared.cursor.lock().unwrap() = Some(Arc::new(shape));
}

fn protocol_error(message: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message.into())
}

fn fill(r: &mut impl Read, buffer: &mut Vec<u8>, length: usize) -> io::Result<()> {
    buffer.resize(length, 0);
    r.read_exact(buffer)
}

fn discard(r: &mut impl Read, length: u64) -> io::Result<()> {
    io::copy(&mut r.take(length), &mut io::sink())?;
    Ok(())
}

fn read_u8(r: &mut impl Read) -> io::Result<u8> {
    let mut b = [0u8; 1];
    r.read_exact(&mut b)?;
    Ok(b[0])
}

fn read_u16(r: &mut impl Read) -> io::Result<u16> {
    let mut b = [0u8; 2];
    r.read_exact(&mut b)?;
    Ok(u16::from_be_bytes(b))
}

fn read_u32(r: &mut impl Read) -> io::Result<u32> {
    let mut b = [0u8; 4];
    r.read_exact(&mut b)?;
    Ok(u32::from_be_bytes(b))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fast_scans_only_for_recently_changing_visible_screens() {
        assert_eq!(nudge_delay(false, Duration::ZERO), HIDDEN_REFRESH);
        assert_eq!(nudge_delay(true, Duration::from_millis(50)), Duration::from_millis(30));
        assert_eq!(nudge_delay(true, Duration::from_millis(180)), NUDGE);
        assert_eq!(nudge_delay(true, Duration::MAX), NUDGE);
    }

    fn shared(width: usize, height: usize) -> Shared {
        Shared::new(Frame::blank(width, height))
    }

    fn rect(x: u16, y: u16, w: u16, h: u16, encoding: i32, body: &[u8]) -> Vec<u8> {
        let mut m = Vec::new();
        [x, y, w, h].iter().for_each(|v| m.extend_from_slice(&v.to_be_bytes()));
        m.extend_from_slice(&encoding.to_be_bytes());
        m.extend_from_slice(body);
        m
    }

    fn update(shared: &Shared, rects: &[Vec<u8>]) -> io::Result<Vec<DisplayEvent>> {
        read_update(&mut rects.concat().as_slice(), rects.len() as u16, shared, Peer::Machine, &mut Vec::new())
    }

    #[test]
    fn raw_and_overlapping_copy() {
        let s = shared(3, 3);
        let body: Vec<u8> = (1..=3u32).flat_map(|v| v.to_le_bytes()).collect();
        let events =
            update(&s, &[rect(0, 0, 1, 3, ENC_RAW, &body), rect(0, 1, 1, 2, ENC_COPY_RECT, &[0, 0, 0, 0])]).unwrap();
        assert_eq!(events, [DisplayEvent::Updated]);
        // Moving rows down over themselves must copy bottom-up: 1,2,3 becomes 1,1,2.
        assert_eq!(s.frame.lock().unwrap().read(&Area { x: 0, y: 0, w: 1, h: 3 }), [1, 1, 2]);
        assert_eq!(*s.dirty.lock().unwrap(), Some(Area { x: 0, y: 0, w: 1, h: 3 }));
    }

    #[test]
    fn out_of_bounds_updates_are_refused() {
        let s = shared(2, 2);
        assert!(update(&s, &[rect(1, 0, 2, 1, ENC_RAW, &[0; 8])]).is_err());
        assert!(update(&s, &[rect(0, 0, 1, 1, ENC_COPY_RECT, &[0, 5, 0, 0])]).is_err());
        assert!(update(&s, &[rect(0, 0, 20000, 1, ENC_DESKTOP_SIZE, &[])]).is_err());
    }

    #[test]
    fn resize_clears_the_frame_and_failed_requests_do_not() {
        let s = shared(2, 2);
        let layout = [1u8, 0, 0, 0].into_iter().chain([0; 16]).collect::<Vec<_>>();
        assert_eq!(
            update(&s, &[rect(0, 0, 4, 3, ENC_EXTENDED_DESKTOP_SIZE, &layout)]).unwrap(),
            [DisplayEvent::Resized]
        );
        assert!(s.resizable.load(Ordering::Relaxed));
        assert!(update(&s, &[rect(1, 3, 9, 9, ENC_EXTENDED_DESKTOP_SIZE, &layout)]).unwrap().is_empty());
        let frame = s.frame.lock().unwrap();
        assert_eq!((frame.width, frame.height, frame.stride), (4, 3, 4));
    }

    #[test]
    fn masked_cursor_becomes_transparent() {
        let s = shared(1, 1);
        let mut body = [0x11u8, 0x22, 0x33, 0].repeat(2);
        body.push(0b0100_0000);
        assert_eq!(update(&s, &[rect(1, 0, 2, 1, ENC_RICH_CURSOR, &body)]).unwrap(), [DisplayEvent::Cursor]);
        let cursor = s.cursor.lock().unwrap().clone().unwrap();
        assert_eq!(cursor.pixels, [0, 0xFF332211]);
        assert_eq!((cursor.hot_x, cursor.hot_y), (1, 0));
    }

    #[test]
    fn pointer_mode_and_leds() {
        let s = shared(1, 1);
        s.locks_corrected.store(true, Ordering::Relaxed);
        let messages = [rect(0, 0, 0, 0, ENC_POINTER_MODE, &[]), rect(0, 0, 0, 0, ENC_LED_STATE, &[4])];
        assert_eq!(update(&s, &messages).unwrap(), [DisplayEvent::Pointer]);
        assert!(!s.absolute.load(Ordering::Relaxed));
        assert_eq!(s.leds.load(Ordering::Relaxed), 4);
        assert!(!s.locks_corrected.load(Ordering::Relaxed), "this guest reports its lights");
        assert!(update(&s, &messages).unwrap().is_empty());
    }
}
