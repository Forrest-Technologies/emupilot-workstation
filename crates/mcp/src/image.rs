//! Pictures of guest screens, small enough for models to see them as they are.

use crate::protocol::Permit;
use anyhow::{Context, Result, ensure};
use emupilot_core::display::{Area, CursorShape, Display};
use std::sync::{Arc, LazyLock, atomic::AtomicUsize};

/// Models scale larger pictures down by themselves, and then the coordinates they answer with are off.
const LONGEST_EDGE: usize = 1568;
const PATCH: usize = 28;
const MOST_PATCHES: usize = 1568;

pub struct Picture {
    pub width: usize,
    pub height: usize,
    /// `0x??RRGGBB`
    pub pixels: Vec<u32>,
}

/// The size in which a picture of that size is shown.
pub fn fit(width: usize, height: usize) -> (usize, usize) {
    let fits =
        |(w, h): (usize, usize)| w.max(h) <= LONGEST_EDGE && w.div_ceil(PATCH) * h.div_ceil(PATCH) <= MOST_PATCHES;
    if width == 0 || height == 0 || fits((width, height)) {
        return (width, height);
    }
    let long = width.max(height);
    let scaled = |edge: usize| {
        let side = |s: usize| ((s * edge + long / 2) / long).max(1);
        (side(width), side(height))
    };
    let (mut fitting, mut too_large) = (1, long);
    while too_large - fitting > 1 {
        let middle = (fitting + too_large) / 2;
        if fits(scaled(middle)) { fitting = middle } else { too_large = middle }
    }
    scaled(fitting)
}

// Charge copies while the display is locked, before reading pixels. A resize
// cannot turn a small reservation into a larger allocation. Two 8K frames
// fit so a waiter can compare the last generation to the current one.
const MAX_PIXELS: usize = 32 << 20;
static COPIES: LazyLock<Arc<AtomicUsize>> = LazyLock::new(Arc::default);

pub struct Snapshot {
    pub picture: Picture,
    pub(crate) _bytes: Permit,
}

impl Snapshot {
    /// Reserve both the source buffer and converted pixels before decoding.
    pub fn load(width: usize, height: usize, read: impl FnOnce() -> Result<Vec<u32>>) -> Result<Self> {
        ensure!((1..=16384).contains(&width) && (1..=16384).contains(&height), "Invalid picture dimensions.");
        let count = width * height;
        let bytes = reserve_pixels(&COPIES, count)?;
        let _source = reserve_pixels(&COPIES, count)?;
        let pixels = read()?;
        ensure!(pixels.len() == count, "Unexpected picture dimensions.");
        Ok(Self { picture: Picture { width, height, pixels }, _bytes: bytes })
    }
}

fn reserve_pixels(used: &Arc<AtomicUsize>, pixels: usize) -> Result<Permit> {
    ensure!(pixels <= MAX_PIXELS, "The screen is too large. Reduce the guest resolution.");
    Permit::many(used, pixels * 4, 256 << 20).context("Screen capture is busy. Try again shortly.")
}

pub(crate) fn snapshot(display: &Display, area: Option<Area>) -> Result<Snapshot> {
    display.with_frame(|frame| {
        let all = Area { x: 0, y: 0, w: frame.width, h: frame.height };
        let area = area.unwrap_or(all);
        ensure!(frame.contains(&area), "The display changed size. Request a new screenshot.");
        let bytes = reserve_pixels(&COPIES, area.w.saturating_mul(area.h))?;
        let picture = Picture { width: area.w, height: area.h, pixels: frame.read(&area) };
        Ok(Snapshot { picture, _bytes: bytes })
    })
}

/// A busy screen can be checked on the next desktop readiness tick.
pub fn has_content(display: &Display) -> bool {
    capture(display, None, None).is_ok_and(|shot| !shot.picture.is_blank())
}

/// What an area of the screen shows right now, with the pointer drawn where the guest would show it.
pub(crate) fn capture(display: &Display, area: Option<Area>, pointer: Option<(usize, usize)>) -> Result<Snapshot> {
    let mut shot = snapshot(display, area)?;
    let (left, top) = area.map_or((0, 0), |r| (r.x, r.y));
    let spot = match display.cursor_spot() {
        Some(spot) => spot,
        None => pointer.map(|(x, y)| (x as i32, y as i32)),
    };
    if let (Some((x, y)), Some(shape)) = (spot, display.cursor()) {
        draw(&mut shot.picture, &shape, x - left as i32, y - top as i32);
    }
    Ok(shot)
}

fn draw(picture: &mut Picture, shape: &CursorShape, x: i32, y: i32) {
    let (left, top) = (x - shape.hot_x as i32, y - shape.hot_y as i32);
    for (row, line) in shape.pixels.chunks_exact(shape.width.max(1)).enumerate() {
        for (column, color) in line.iter().enumerate() {
            let (px, py) = (left + column as i32, top + row as i32);
            if px < 0 || py < 0 || px as usize >= picture.width || py as usize >= picture.height {
                continue;
            }
            let below = &mut picture.pixels[py as usize * picture.width + px as usize];
            let rest = 255 - (color >> 24);
            let mix = |shift: u32| ((color >> shift & 255) + (*below >> shift & 255) * rest / 255).min(255) << shift;
            *below = mix(16) | mix(8) | mix(0);
        }
    }
}

impl Picture {
    /// Whether there is nothing to see, as on a screen that is asleep.
    pub fn is_blank(&self) -> bool {
        self.pixels.first().is_none_or(|first| self.pixels.iter().all(|p| (p ^ first) & 0xFF_FFFF == 0))
    }

    /// Averages the pixels that fall into each new one, which keeps small text readable.
    pub fn shrunk_to(self, width: usize, height: usize) -> Picture {
        if (width, height) == (self.width, self.height) || width == 0 || height == 0 {
            return self;
        }
        let columns = shares(self.width, width);
        let rows = shares(self.height, height);
        let channel = |pixel: u32, i: usize| (pixel >> (16 - 8 * i) & 255) as f32;
        let mut pixels = Vec::with_capacity(width * height);
        let mut sums = vec![[0f32; 3]; width];
        for row in &rows {
            sums.fill([0.0; 3]);
            for (y, weight) in row {
                let line = &self.pixels[y * self.width..][..self.width];
                for (sum, column) in sums.iter_mut().zip(&columns) {
                    for (x, share) in column {
                        let part = weight * share;
                        for (i, s) in sum.iter_mut().enumerate() {
                            *s += channel(line[*x], i) * part;
                        }
                    }
                }
            }
            pixels.extend(sums.iter().map(|s| {
                let byte = |i: usize| (s[i] + 0.5).min(255.0) as u32;
                byte(0) << 16 | byte(1) << 8 | byte(2)
            }));
        }
        Picture { width, height, pixels }
    }

    /// Repeats pixels, for a closer look at a small part.
    pub fn enlarged(self, times: usize) -> Picture {
        if times < 2 {
            return self;
        }
        let mut pixels = Vec::with_capacity(self.pixels.len() * times * times);
        for line in self.pixels.chunks_exact(self.width.max(1)) {
            let wide: Vec<u32> = line.iter().flat_map(|p| std::iter::repeat_n(*p, times)).collect();
            (0..times).for_each(|_| pixels.extend_from_slice(&wide));
        }
        Picture { width: self.width * times, height: self.height * times, pixels }
    }

    pub fn from_png(bytes: &[u8]) -> Result<Snapshot> {
        let mut decoder = png::Decoder::new(std::io::Cursor::new(bytes));
        decoder.set_transformations(png::Transformations::normalize_to_color8());
        let mut reader = decoder.read_info()?;
        let (w, h) = reader.info().size();
        ensure!(u64::from(w) * u64::from(h) <= MAX_PIXELS as u64, "the picture is too large");
        let size = reader.output_buffer_size().filter(|s| *s <= 256 << 20).context("the picture is too large")?;
        Snapshot::load(w as usize, h as usize, || {
            let mut bytes = vec![0; size];
            let info = reader.next_frame(&mut bytes)?;
            let channels = info.color_type.samples();
            // Shades of grey have one channel, or two with transparency.
            let pixel = |c: &[u8]| {
                let (r, g, b) = if channels < 3 { (c[0], c[0], c[0]) } else { (c[0], c[1], c[2]) };
                u32::from_be_bytes([0, r, g, b])
            };
            let pixels = bytes[..info.buffer_size()].chunks_exact(channels).map(pixel).collect();
            Ok(pixels)
        })
    }

    pub fn png(&self) -> Result<Vec<u8>> {
        let mut bytes = Vec::new();
        let mut encoder = png::Encoder::new(&mut bytes, self.width as u32, self.height as u32);
        encoder.set_color(png::ColorType::Rgb);
        encoder.set_depth(png::BitDepth::Eight);
        encoder.set_compression(png::Compression::Fast);
        let mut writer = encoder.write_header()?;
        let colors: Vec<u8> = self.pixels.iter().flat_map(|p| [(p >> 16) as u8, (p >> 8) as u8, *p as u8]).collect();
        writer.write_image_data(&colors)?;
        writer.finish()?;
        Ok(bytes)
    }
}

/// For each of `new` places, the old ones that fall into it with their shares of it.
fn shares(old: usize, new: usize) -> Vec<Vec<(usize, f32)>> {
    let step = old as f64 / new as f64;
    (0..new)
        .map(|i| {
            let (start, end) = (i as f64 * step, (i + 1) as f64 * step);
            let last = (end.ceil() as usize).min(old);
            (start as usize..last)
                .map(|at| (at, ((end.min(at as f64 + 1.0) - start.max(at as f64)) / step) as f32))
                .filter(|(_, share)| *share > 0.0)
                .collect()
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn screen_copies_share_capacity_across_clients_and_release_it() {
        let used = Arc::default();
        let copies: Vec<_> = (0..6).map(|_| reserve_pixels(&used, 3840 * 2160).unwrap()).collect();
        assert!(reserve_pixels(&used, MAX_PIXELS).is_err());
        assert!(reserve_pixels(&used, MAX_PIXELS + 1).is_err());
        drop(copies);
        let first = reserve_pixels(&used, MAX_PIXELS).unwrap();
        let second = reserve_pixels(&used, MAX_PIXELS).unwrap();
        assert!(reserve_pixels(&used, 1).is_err());
        drop((first, second));
        assert_eq!(used.load(std::sync::atomic::Ordering::Relaxed), 0);
    }

    #[test]
    fn extreme_aspect_ratios_are_refused_before_allocating() {
        assert!(Snapshot::load(1, MAX_PIXELS, || panic!("must not decode")).is_err());
        assert!(Snapshot::load(MAX_PIXELS, 1, || panic!("must not decode")).is_err());
    }

    #[test]
    fn pictures_fit_what_models_see() {
        assert_eq!(fit(1280, 800), (1280, 800));
        assert_eq!(fit(1024, 768), (1024, 768));
        for (w, h) in [(1920, 1080), (3840, 2160), (2560, 1600), (1080, 1920), (3440, 1440)] {
            let (sw, sh) = fit(w, h);
            assert!(sw.max(sh) <= 1568 && sw.div_ceil(28) * sh.div_ceil(28) <= 1568, "{sw}x{sh}");
            assert!((w as f64 / h as f64 - sw as f64 / sh as f64).abs() < 0.01, "{sw}x{sh}");
            assert!(sw * sh > 1_000_000, "{sw}x{sh}");
        }
        assert_eq!(fit(0, 0), (0, 0));
    }

    #[test]
    fn shrinking_averages() {
        let white_and_black = Picture { width: 4, height: 2, pixels: [0xFF_FFFF, 0, 0xFF_0000, 0xFF_0000].repeat(2) };
        let small = white_and_black.shrunk_to(2, 1);
        assert_eq!(small.pixels, [0x80_8080, 0xFF_0000]);
        let odd = Picture { width: 3, height: 1, pixels: vec![0x30, 0x60, 0x90] }.shrunk_to(2, 1);
        assert_eq!(odd.pixels, [0x40, 0x80]);
    }

    #[test]
    fn the_pointer_is_drawn_over_the_picture() {
        let mut picture = Picture { width: 3, height: 2, pixels: vec![0x10_1010; 6] };
        let shape =
            CursorShape { width: 2, height: 2, hot_x: 1, hot_y: 1, pixels: vec![0xFFFF_FFFF, 0, 0, 0x8080_0000] };
        draw(&mut picture, &shape, 0, 0);
        assert_eq!(picture.pixels[0], 0x87_0707);
        assert_eq!(picture.pixels[1], 0x10_1010);
        draw(&mut picture, &shape, 1, 1);
        assert_eq!(picture.pixels[0], 0xFF_FFFF);
    }

    #[test]
    fn pictures_become_png_files() {
        let picture = Picture { width: 2, height: 1, pixels: vec![0x12_3456, 0xFF_0000] }.enlarged(3);
        assert!(!picture.is_blank());
        let decoder = png::Decoder::new(std::io::Cursor::new(picture.png().unwrap()));
        let mut reader = decoder.read_info().unwrap();
        let mut bytes = vec![0; reader.output_buffer_size().unwrap()];
        let info = reader.next_frame(&mut bytes).unwrap();
        assert_eq!((info.width, info.height), (6, 3));
        assert_eq!(bytes[..3], [0x12, 0x34, 0x56]);
        assert_eq!(bytes[bytes.len() - 3..], [0xFF, 0, 0]);
        let shot = Picture::from_png(&picture.png().unwrap()).unwrap();
        let again = shot.picture;
        assert_eq!((again.width, again.height, again.pixels), (6, 3, picture.pixels));
    }
}
