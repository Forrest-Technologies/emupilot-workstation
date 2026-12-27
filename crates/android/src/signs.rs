//! The signs that programs draw pictures with in a terminal: frames, blocks, dots and arrows. Letters of a font leave
//! gaps between two cells, so these are drawn to the edges instead.

use crate::canvas::{Canvas, Rect};

/// The lines of the signs from U+2500 on, to the left, up, right and down: none, thin, thick or double. Those that no
/// line goes through are zero, and left to the font.
const FRAMES: [u16; 128] = [
    1010, 2020, 101, 202, 1010, 2020, 101, 202, 1010, 2020, 101, 202, 11, 21, 12, 22, // ─ to ┏
    1001, 2001, 1002, 2002, 110, 120, 210, 220, 1100, 2100, 1200, 2200, 111, 121, 211, 112, // ┐ to ┟
    212, 221, 122, 222, 1101, 2101, 1201, 1102, 1202, 2201, 2102, 2202, 1011, 2011, 1021, 2021, // ┠ to ┯
    1012, 2012, 1022, 2022, 1110, 2110, 1120, 2120, 1210, 2210, 1220, 2220, 1111, 2111, 1121, 2121, // ┰ to ┿
    1211, 1112, 1212, 2211, 1221, 2112, 1122, 2221, 2122, 2212, 1222, 2222, 1010, 2020, 101, 202, // ╀ to ╏
    3030, 303, 31, 13, 33, 3001, 1003, 3003, 130, 310, 330, 3100, 1300, 3300, 131, 313, // ═ to ╟
    333, 3101, 1303, 3303, 3031, 1013, 3033, 3130, 1310, 3330, 3131, 1313, 3333, 11, 1001, 1100, // ╠ to ╯
    110, 0, 0, 0, 1000, 100, 10, 1, 2000, 200, 20, 2, 1020, 102, 2010, 201, // ╰ to ╿
];
/// The quarters of the signs from U+2596 on: top left, top right, bottom left, bottom right.
const QUARTERS: [u8; 10] = [4, 8, 1, 13, 9, 7, 11, 2, 6, 14];

/// Draws a sign into its cell. False for one that a font has to draw.
pub fn draw(c: &mut Canvas, sign: char, r: Rect, color: u32) -> bool {
    let code = sign as u32;
    let part = |of: i32, n: i32| (of * n + 4) / 8;
    match code {
        0x2500..=0x257f => {
            let lines = FRAMES[code as usize - 0x2500];
            frame(c, [lines / 1000, lines / 100 % 10, lines / 10 % 10, lines % 10], r, color);
            return lines != 0;
        }
        0x2580 => c.fill(Rect::new(r.x, r.y, r.w, part(r.h, 4)), color),
        0x2581..=0x2588 => {
            let high = part(r.h, code as i32 - 0x2580).max(1);
            c.fill(Rect::new(r.x, r.bottom() - high, r.w, high), color);
        }
        0x2589..=0x258f => c.fill(Rect::new(r.x, r.y, part(r.w, 0x2590 - code as i32).max(1), r.h), color),
        0x2590 => c.fill(Rect::new(r.x + part(r.w, 4), r.y, r.w - part(r.w, 4), r.h), color),
        0x2591..=0x2593 => c.shade(r, color, (code - 0x2590) as u8 * 64),
        0x2594 => c.fill(Rect::new(r.x, r.y, r.w, part(r.h, 1).max(1)), color),
        0x2595 => c.fill(Rect::new(r.right() - part(r.w, 1).max(1), r.y, part(r.w, 1).max(1), r.h), color),
        0x2596..=0x259f => {
            let (wide, high) = (part(r.w, 4), part(r.h, 4));
            for quarter in (0..4).filter(|q| QUARTERS[code as usize - 0x2596] >> q & 1 == 1) {
                let (x, w) = if quarter & 1 == 0 { (r.x, wide) } else { (r.x + wide, r.w - wide) };
                let (y, h) = if quarter & 2 == 0 { (r.y, high) } else { (r.y + high, r.h - high) };
                c.fill(Rect::new(x, y, w, h), color);
            }
        }
        0x2800..=0x28ff => {
            let size = (r.w / 4).max(1);
            for dot in (0..8).filter(|dot| code >> dot & 1 == 1) {
                let (column, row) = if dot < 6 { (dot / 3, dot % 3) } else { (dot - 6, 3) };
                let x = r.x + r.w * (1 + 2 * column) / 4 - size / 2;
                let y = r.y + r.h * (1 + 2 * row) / 8 - size / 2;
                c.round(Rect::new(x, y, size, size), if size < 4 { 0 } else { size / 2 }, color);
            }
        }
        // The arrows between the parts of a prompt, which only special fonts have.
        0xe0b0..=0xe0b3 => {
            let thin = (r.w / 8).max(1);
            for row in 0..r.h {
                let far = (r.w * (r.h - (2 * row + 1 - r.h).abs()) / r.h).clamp(1, r.w);
                let from = if code & 1 == 0 { 0 } else { (far - thin).max(0) };
                let x = if code < 0xe0b2 { r.x + from } else { r.right() - far };
                c.fill(Rect::new(x, r.y + row, far - from, 1), color);
            }
        }
        _ => return false,
    }
    true
}

/// Lines from the middle of a cell to its edges.
fn frame(c: &mut Canvas, lines: [u16; 4], r: Rect, color: u32) {
    let thin = (r.w / 8).max(1);
    let gap = (r.w / 6).max(thin);
    let (cx, cy) = (r.x + r.w / 2, r.y + r.h / 2);
    for arm in 0..4 {
        // What crosses it: first what is above or on the left.
        let (first, second) = if arm % 2 == 0 { (lines[1], lines[3]) } else { (lines[0], lines[2]) };
        let mut line = |across: i32, thick: i32, from: i32| {
            // It covers what it begins at, so that two lines make a corner.
            let half = thick / 2;
            let across = across - half;
            let to = match arm {
                0 => Rect::new(r.x, cy + across, cx - from - half + thick - r.x, thick),
                1 => Rect::new(cx + across, r.y, thick, cy - from - half + thick - r.y),
                2 => Rect::new(cx + from - half, cy + across, r.right() - cx - from + half, thick),
                _ => Rect::new(cx + across, cy + from - half, thick, r.bottom() - cy - from + half),
            };
            c.fill(to, color);
        };
        let goes_on = lines[(arm + 2) % 4] != 0;
        match lines[arm] {
            0 => {}
            3 => {
                for (across, side, other) in [(-gap, first, second), (gap, second, first)] {
                    let from = match (side, other) {
                        (3, _) => gap,
                        (0, 3) => -gap,
                        _ => 0,
                    };
                    line(across, thin, from);
                }
            }
            weight => {
                let from = match (first, second) {
                    (3, 3) if !goes_on => gap,
                    (3, _) | (_, 3) if !goes_on => -gap,
                    _ => 0,
                };
                line(0, thin * weight as i32, from);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::canvas::Fonts;

    /// The sign as rows of dots and signs, in a cell of 9 by 9.
    fn drawn(sign: char) -> Vec<String> {
        let mut fonts = Fonts::default();
        let mut pixels = vec![0; 81];
        let mut canvas = Canvas::new(&mut pixels, 9, 9, 9, &mut fonts);
        assert!(draw(&mut canvas, sign, Rect::new(0, 0, 9, 9), 0xffffff));
        pixels.chunks(9).map(|row| row.iter().map(|p| if *p == 0 { '.' } else { '#' }).collect()).collect()
    }

    #[test]
    fn lines_reach_the_edges_and_meet() {
        assert_eq!(drawn('─')[4], "#########");
        assert!(drawn('│').iter().all(|row| row == "....#...."));
        assert_eq!(drawn('┌')[3..6], [".........", "....#####", "....#...."]);
        assert_eq!(drawn('┼')[3..6], ["....#....", "#########", "....#...."]);
        assert_eq!(drawn('╔')[2..7], [".........", "...######", "...#.....", "...#.####", "...#.#..."]);
        assert_eq!(drawn('╣')[2..6], ["...#.#...", "####.#...", ".....#...", "####.#..."]);
        assert_eq!(drawn('╟')[4], "...#.####");
    }

    #[test]
    fn blocks_and_dots_are_where_they_belong() {
        assert!(drawn('█').iter().all(|row| row == "#########"));
        assert_eq!((drawn('▀')[0].as_str(), drawn('▀')[8].as_str()), ("#########", "........."));
        assert_eq!((drawn('▚')[0].as_str(), drawn('▚')[8].as_str()), ("#####....", ".....####"));
        assert_eq!(drawn('⠁').concat().matches('#').count(), 4, "one dot");
        assert_eq!(drawn('\u{e0b0}')[4], "#########", "the tip of an arrow");
        assert!(drawn('\u{e0b0}')[0].starts_with("#."));
    }

    #[test]
    fn letters_are_left_to_the_font() {
        let mut fonts = Fonts::default();
        let mut pixels = vec![0; 81];
        let mut canvas = Canvas::new(&mut pixels, 9, 9, 9, &mut fonts);
        assert!(!"a漢╱€".chars().any(|sign| draw(&mut canvas, sign, Rect::new(0, 0, 9, 9), 0xffffff)));
    }
}
