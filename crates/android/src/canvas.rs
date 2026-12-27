//! Drawing into the pixels of a window: boxes, text and the picture of a guest.
//!
//! Nothing here knows about Android, so every screen can be drawn and looked at on a desktop too.

use fontdue::{Font, FontSettings, Metrics};
use std::collections::HashMap;

/// A box on the screen, in pixels.
#[derive(Clone, Copy, Default, Debug, PartialEq)]
pub struct Rect {
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
}

impl Rect {
    pub const fn new(x: i32, y: i32, w: i32, h: i32) -> Self {
        Self { x, y, w, h }
    }

    pub fn right(self) -> i32 {
        self.x + self.w
    }

    pub fn bottom(self) -> i32 {
        self.y + self.h
    }

    pub fn contains(self, x: i32, y: i32) -> bool {
        x >= self.x && y >= self.y && x < self.right() && y < self.bottom()
    }

    /// Smaller by `by` on every side.
    pub fn inset(self, by: i32) -> Self {
        Self::new(self.x + by, self.y + by, (self.w - 2 * by).max(0), (self.h - 2 * by).max(0))
    }

    /// What both have in common.
    pub fn both(self, other: Self) -> Self {
        let (x, y) = (self.x.max(other.x), self.y.max(other.y));
        Self::new(x, y, (self.right().min(other.right()) - x).max(0), (self.bottom().min(other.bottom()) - y).max(0))
    }

    /// The `index`th of `count` equal columns.
    pub fn column(self, index: i32, count: i32) -> Self {
        let from = self.x + self.w * index / count;
        Self::new(from, self.y, self.x + self.w * (index + 1) / count - from, self.h)
    }
}

/// Where a text goes in its box.
#[derive(Clone, Copy, PartialEq)]
pub enum Align {
    Left,
    Center,
    Right,
}

/// A window stores red in the lowest byte; colours are written as `0xRRGGBB`.
pub fn pixel(color: u32) -> u32 {
    0xff00_0000 | ((color & 0xff) << 16) | (color & 0xff00) | ((color >> 16) & 0xff)
}

/// `over` on top of `under` with `alpha` of 255 hiding it completely. Both are pixels of a window.
fn blend(under: u32, over: u32, alpha: u32) -> u32 {
    // Out of 256, so that two colours can be mixed at once without one running into the other.
    let alpha = alpha + (alpha >> 7);
    let mix = |mask: u32| (((over & mask) * alpha + (under & mask) * (256 - alpha)) >> 8) & mask;
    0xff00_0000 | mix(0x00ff_00ff) | mix(0x0000_ff00)
}

/// The fonts of the app and the letters they already drew.
#[derive(Default)]
pub struct Fonts {
    ui: Option<Font>,
    mono: Option<Font>,
    /// Has the signs the others lack, such as arrows.
    spare: Option<Font>,
    drawn: HashMap<(bool, char, u16), (Metrics, Vec<u8>)>,
}

impl Fonts {
    /// `mono` is for terminals, and `spare` for signs the others lack. Without fonts nothing is written, which is
    /// enough to test where things are.
    pub fn new(ui: Option<Vec<u8>>, mono: Option<Vec<u8>>, spare: Option<Vec<u8>>) -> Self {
        let load = |bytes: Option<Vec<u8>>| bytes.and_then(|b| Font::from_bytes(b, FontSettings::default()).ok());
        let (ui, mono, spare) = (load(ui), load(mono), load(spare));
        // Whatever is there writes: an app without letters cannot even say what is wrong.
        let ui = ui.or_else(|| spare.clone());
        Self { ui, mono, spare, drawn: HashMap::new() }
    }

    pub fn has_text(&self) -> bool {
        self.ui.is_some()
    }

    /// The font that has the letter: a terminal font rarely has every sign.
    fn font(&self, mono: bool, letter: char) -> Option<&Font> {
        let wanted = if mono { self.mono.as_ref().or(self.ui.as_ref()) } else { self.ui.as_ref() };
        let has = |font: &&Font| font.lookup_glyph_index(letter) != 0;
        wanted.filter(has).or(self.ui.as_ref().filter(has)).or(self.spare.as_ref().filter(has)).or(wanted)
    }

    fn advance(&self, letter: char, size: i32) -> f32 {
        match self.font(false, letter) {
            Some(font) => font.metrics(letter, size as f32).advance_width,
            None => size as f32 * 0.55,
        }
    }

    /// How wide a text is.
    pub fn width(&self, text: &str, size: i32) -> i32 {
        text.chars().map(|c| self.advance(c, size)).sum::<f32>().ceil() as i32
    }

    /// The text in lines that fit into `width`, broken between words where that is possible.
    pub fn wrap(&self, text: &str, size: i32, width: i32) -> Vec<String> {
        let mut lines = Vec::new();
        for paragraph in text.split('\n') {
            let mut line = String::new();
            for word in paragraph.split(' ') {
                let longer = if line.is_empty() { word.to_owned() } else { format!("{line} {word}") };
                if self.width(&longer, size) <= width || line.is_empty() {
                    line = longer;
                } else {
                    lines.push(std::mem::replace(&mut line, word.to_owned()));
                }
                // A word that is wider than the line, such as a path, is cut where the line ends.
                while self.width(&line, size) > width && line.chars().count() > 1 {
                    let mut fits = String::new();
                    for c in line.chars() {
                        if self.width(&format!("{fits}{c}"), size) > width && !fits.is_empty() {
                            break;
                        }
                        fits.push(c);
                    }
                    let rest = line[fits.len()..].to_owned();
                    lines.push(fits);
                    line = rest;
                }
            }
            lines.push(line);
        }
        lines
    }

    fn glyph(&mut self, mono: bool, letter: char, size: i32) -> Option<&(Metrics, Vec<u8>)> {
        let key = (mono, letter, size as u16);
        if !self.drawn.contains_key(&key) {
            let drawn = self.font(mono, letter)?.rasterize(letter, size as f32);
            // Terminals with many sizes and signs must not fill the memory of a phone.
            if self.drawn.len() > 4000 {
                self.drawn.clear();
            }
            self.drawn.insert(key, drawn);
        }
        self.drawn.get(&key)
    }

    /// How far below the top of a line of that height the letters stand.
    fn baseline(&self, mono: bool, size: i32, height: i32) -> i32 {
        let font = if mono { self.mono.as_ref().or(self.ui.as_ref()) } else { self.ui.as_ref() };
        let Some(line) = font.and_then(|f| f.horizontal_line_metrics(size as f32)) else { return height * 3 / 4 };
        ((height as f32 + line.ascent + line.descent) / 2.0).round() as i32
    }
}

/// The pixels being drawn, and the part of them that may change.
pub struct Canvas<'a> {
    pub pixels: &'a mut [u32],
    /// Pixels from one row to the next, which may be more than the width.
    pub stride: usize,
    pub w: i32,
    pub h: i32,
    pub fonts: &'a mut Fonts,
    clip: Rect,
}

impl<'a> Canvas<'a> {
    pub fn new(pixels: &'a mut [u32], stride: usize, w: i32, h: i32, fonts: &'a mut Fonts) -> Self {
        assert!(stride >= w as usize && pixels.len() >= stride * h as usize);
        Self { pixels, stride, w, h, fonts, clip: Rect::new(0, 0, w, h) }
    }

    pub fn all(&self) -> Rect {
        Rect::new(0, 0, self.w, self.h)
    }

    /// Limits drawing to a box, and says what the limit was.
    pub fn clip(&mut self, to: Rect) -> Rect {
        let to = to.both(self.all());
        std::mem::replace(&mut self.clip, to)
    }

    fn row(&mut self, y: i32, from: i32, to: i32) -> &mut [u32] {
        let (from, to) = (from.max(self.clip.x), to.min(self.clip.right()));
        if y < self.clip.y || y >= self.clip.bottom() || from >= to {
            return &mut [];
        }
        let start = y as usize * self.stride;
        &mut self.pixels[start + from as usize..start + to as usize]
    }

    pub fn fill(&mut self, r: Rect, color: u32) {
        self.round(r, 0, color);
    }

    /// A box with round corners.
    pub fn round(&mut self, r: Rect, radius: i32, color: u32) {
        let radius = radius.min(r.w / 2).min(r.h / 2).max(0);
        let color = pixel(color);
        for y in r.y..r.bottom() {
            let dy = (radius - (y - r.y).min(r.bottom() - 1 - y)).max(0);
            let dx = radius - ((radius * radius - dy * dy) as f32).sqrt() as i32;
            self.row(y, r.x + dx, r.right() - dx).fill(color);
        }
    }

    /// Darkens or tints what is already there.
    pub fn shade(&mut self, r: Rect, color: u32, alpha: u8) {
        let color = pixel(color);
        for y in r.y..r.bottom() {
            for p in self.row(y, r.x, r.right()) {
                *p = blend(*p, color, alpha as u32);
            }
        }
    }

    /// The outline of a box with round corners.
    pub fn frame(&mut self, r: Rect, radius: i32, width: i32, color: u32, inside: u32) {
        self.round(r, radius, color);
        self.round(r.inset(width), (radius - width).max(0), inside);
    }

    fn letter(&mut self, mono: bool, letter: char, size: i32, left: i32, base: i32, color: u32) {
        let clip = self.clip;
        let stride = self.stride;
        let Some((m, mask)) = self.fonts.glyph(mono, letter, size) else { return };
        let (x0, y0) = (left + m.xmin, base - m.ymin - m.height as i32);
        for j in 0..m.height as i32 {
            let y = y0 + j;
            if y < clip.y || y >= clip.bottom() {
                continue;
            }
            for i in 0..m.width as i32 {
                let x = x0 + i;
                let alpha = mask[j as usize * m.width + i as usize] as u32;
                if alpha != 0 && x >= clip.x && x < clip.right() {
                    let p = &mut self.pixels[y as usize * stride + x as usize];
                    *p = blend(*p, color, alpha);
                }
            }
        }
    }

    /// One line of text in the middle of the height of its box. What does not fit ends in three dots.
    pub fn text(&mut self, text: &str, r: Rect, size: i32, color: u32, align: Align) {
        let size = size.max(6);
        let mut shown: Vec<char> = text.chars().collect();
        let mut width = self.fonts.width(text, size);
        if width > r.w {
            while !shown.is_empty() && width > r.w {
                shown.pop();
                width = self.fonts.width(&shown.iter().collect::<String>(), size) + self.fonts.width("…", size);
            }
            shown.push('…');
        }
        let mut x = match align {
            Align::Left => r.x as f32,
            Align::Center => r.x as f32 + (r.w - width) as f32 / 2.0,
            Align::Right => (r.right() - width) as f32,
        };
        let base = r.y + self.fonts.baseline(false, size, r.h);
        let before = self.clip(r.both(self.clip));
        for c in shown {
            self.letter(false, c, size, x.round() as i32, base, pixel(color));
            x += self.fonts.advance(c, size);
        }
        self.clip = before;
    }

    /// Several lines that begin at the top of the box. Says how high they are together.
    pub fn paragraph(&mut self, text: &str, r: Rect, size: i32, color: u32) -> i32 {
        let line = size * 3 / 2;
        let lines = self.fonts.wrap(text, size, r.w);
        for (i, text) in lines.iter().enumerate() {
            let at = Rect::new(r.x, r.y + i as i32 * line, r.w, line);
            if at.bottom() <= r.bottom() {
                self.text(text, at, size, color, Align::Left);
            }
        }
        lines.len() as i32 * line
    }

    /// One sign of a terminal in the middle of its cell.
    pub fn cell(&mut self, sign: char, r: Rect, size: i32, color: u32) {
        if crate::signs::draw(self, sign, r, color) {
            return;
        }
        let base = r.y + self.fonts.baseline(true, size, r.h);
        let width = self.fonts.glyph(true, sign, size).map_or(0, |(m, _)| m.advance_width.round() as i32);
        self.letter(true, sign, size, r.x + (r.w - width) / 2, base, pixel(color));
    }

    /// Draws a picture of `0xRRGGBB` pixels, `wide` by `high`, so that it fills `to`. `smooth` mixes neighbours,
    /// which reads better whenever a pixel of the picture is not a whole number of pixels of the window.
    pub fn picture(&mut self, from: &[u32], wide: usize, high: usize, to: Rect, smooth: bool) {
        if wide == 0 || high == 0 || to.w <= 0 || to.h <= 0 || from.len() < wide * high {
            return;
        }
        // Positions in the picture have 16 bits after the point.
        let (step_x, step_y) = (((wide as u64) << 16) / to.w as u64, ((high as u64) << 16) / to.h as u64);
        let visible = to.both(self.clip);
        for y in visible.y..visible.bottom() {
            let at = (y - to.y) as u64 * step_y + step_y / 2;
            let start = y as usize * self.stride;
            let row = &mut self.pixels[start + visible.x as usize..start + visible.right() as usize];
            if !smooth {
                let line = &from[(at >> 16) as usize * wide..][..wide];
                for (i, p) in row.iter_mut().enumerate() {
                    let x = ((visible.x - to.x) as u64 + i as u64) * step_x + step_x / 2;
                    *p = pixel(line[(x >> 16) as usize]);
                }
                continue;
            }
            let at = at.saturating_sub(1 << 15);
            let (top, weight_y) = ((at >> 16) as usize, ((at >> 8) & 0xff) as u32);
            let upper = &from[top * wide..][..wide];
            let lower = &from[(top + 1).min(high - 1) * wide..][..wide];
            for (i, p) in row.iter_mut().enumerate() {
                let x = (((visible.x - to.x) as u64 + i as u64) * step_x + step_x / 2).saturating_sub(1 << 15);
                let (left, weight_x) = ((x >> 16) as usize, ((x >> 8) & 0xff) as u32);
                let right = (left + 1).min(wide - 1);
                let mix = |a: u32, b: u32, weight: u32| {
                    let part = |mask: u32| (((a & mask) * (256 - weight) + (b & mask) * weight) >> 8) & mask;
                    part(0x00ff_00ff) | part(0x0000_ff00)
                };
                let above = mix(upper[left], upper[right], weight_x);
                let below = mix(lower[left], lower[right], weight_x);
                *p = pixel(mix(above, below, weight_y));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn boxes_stay_inside_their_limit() {
        let mut fonts = Fonts::default();
        let mut pixels = vec![0u32; 20 * 10];
        let mut c = Canvas::new(&mut pixels, 20, 16, 10, &mut fonts);
        c.clip(Rect::new(2, 2, 4, 4));
        c.fill(Rect::new(-5, -5, 100, 100), 0x112233);
        assert_eq!(pixels.iter().filter(|p| **p != 0).count(), 16);
        assert_eq!(pixels[2 * 20 + 2], 0xff33_2211, "red is the lowest byte");
    }

    #[test]
    fn a_picture_fills_its_box_sharp_or_smooth() {
        let mut fonts = Fonts::default();
        let mut pixels = vec![0u32; 8 * 8];
        let mut c = Canvas::new(&mut pixels, 8, 8, 8, &mut fonts);
        let picture = [0xff0000, 0x00ff00, 0x0000ff, 0xffffff];
        c.picture(&picture, 2, 2, Rect::new(0, 0, 8, 8), false);
        assert_eq!((c.pixels[0], c.pixels[7], c.pixels[63]), (pixel(0xff0000), pixel(0x00ff00), pixel(0xffffff)));
        c.picture(&picture, 2, 2, Rect::new(0, 0, 8, 8), true);
        assert_eq!(c.pixels[0], pixel(0xff0000), "a corner keeps its colour");
        assert!(c.pixels[3] != pixel(0xff0000) && c.pixels[3] != pixel(0x00ff00), "between two there is a mix");
    }

    #[test]
    fn long_text_is_broken_into_lines() {
        let fonts = Fonts::default();
        let lines = fonts.wrap("one two three four", 10, 60);
        assert_eq!(blend(pixel(0x102030), pixel(0xffffff), 0), pixel(0x102030));
        assert_eq!(blend(pixel(0x102030), pixel(0xa0b0c0), 255), pixel(0xa0b0c0));
        assert_eq!(blend(pixel(0x000000), pixel(0x00ff00), 128) & 0xff00ff, 0, "green stays green");
        assert!(lines.len() > 1 && lines.iter().all(|l| fonts.width(l, 10) <= 60), "{lines:?}");
        assert_eq!(lines.join(" "), "one two three four");
        assert!(fonts.wrap("averyveryverylongword", 10, 30).len() > 1);
    }
}
