//! What is selected, and the sheet that offers what can be done with it.

use super::*;
use crate::inspector::extract::Offer;

impl Painter<'_> {
    pub(super) fn extract_button(&self, x: &mut f32, y: f32) {
        let c = self.c;
        let (tip, label) = ("Take these bytes out as a program, data, source code or text (Ctrl+S)", "Extract As...");
        self.i.corner.set((*x + self.button_width(None, label), y + c.u(34.0)));
        self.button(x, y, None, label, Spot::ExtractAs, tip);
    }

    /// The line above the bytes. Returns where it ends.
    pub(super) fn selection(&self, r: Rect) -> f32 {
        let (c, s) = (self.c, self.s);
        let (to, catch) = ("Select To...", "Catch Unpacked Code");
        let widths = [to, "Extract As...", catch].map(|label| self.button_width(None, label) + c.u(6.0));
        let start = r.right() - widths.iter().sum::<f32>() + c.u(6.0);
        let mut x = start;
        self.button(&mut x, r.y, None, to, Spot::SelectTo, "Find where what begins here ends, and select it (Ctrl+T)");
        self.extract_button(&mut x, r.y);
        let tip = "Let the guest run until it executes code that it has only just written in the selection or the program \
                   at the cursor, and pause it there. That is where a packed program really begins.";
        self.button(&mut x, r.y, None, catch, Spot::Catch, tip);
        // The sheets of both buttons open in the same place.
        self.i.corner.set((r.right(), r.bottom() + c.u(6.0)));

        let area = Rect { w: (start - c.u(12.0) - r.x).max(0.0), ..r };
        let Some((first, length)) = s.selected() else {
            let text = "Drag over bytes to select them";
            c.text(text, area, Font::Normal, color::FADED, Align::Left);
            return r.bottom();
        };
        let last = first + (length - 1);
        let size = size_text(length);
        let mut x = r.x;
        let mut part = |text: &str, font: Font, shade: Color, spot: Option<Spot>, tip: &str| {
            let w = c.measure(text, font).min((area.right() - x).max(0.0));
            let place = Rect::new(x, r.y, w, r.h);
            c.text(text, place, font, shade, Align::Left);
            if let Some(spot) = spot {
                if self.is_hot(&spot) {
                    c.fill(Rect::new(x, r.y + (r.h / 2.0 + 8.0 * c.k).round(), w, c.k.floor().max(1.0)), shade);
                }
                self.add(place, spot, tip);
            }
            x += w + c.u(6.0);
        };
        part(&size, Font::Bold, color::HEADING, None, "");
        part("from", Font::Normal, color::MUTED, None, "");
        part(&format!("{first:#x}"), Font::Normal, color::LINK, Some(Spot::SeekStart), "Show the start (Ctrl+Home)");
        part("to", Font::Normal, color::MUTED, None, "");
        part(&format!("{last:#x}"), Font::Normal, color::LINK, Some(Spot::SeekEnd), "Show the end (Ctrl+End)");
        r.bottom()
    }

    pub(super) fn sheet(&self, within: Rect) {
        let (c, s) = (self.c, self.s);
        let Some(sheet) = s.sheet else { return };
        let offers = s.offers();
        let (row, head, pad) = (c.u(32.0), c.u(38.0), c.u(6.0));
        // What does not fit can be scrolled to.
        let fit = ((within.h - head - pad - c.u(10.0)) / row).max(1.0) as usize;
        let visible = offers.len().clamp(1, fit);
        self.i.sheet_rows.set(visible);
        let (w, h) = (c.u(580.0).min(within.w - c.u(24.0)), head + row * visible as f32 + pad);
        let (right, top) = self.i.corner.get();
        let left = (right - w).max(within.x + c.u(12.0)).min(within.right() - c.u(12.0) - w);
        let y = top.min(within.bottom() - c.u(6.0) - h).max(within.y + c.u(4.0));
        let area = Rect::new(left.floor(), y.floor(), w, h);
        // A click anywhere else only closes it.
        self.add(Rect::new(0.0, 0.0, c.width, c.height), Spot::CloseSheet, "");
        c.fill(within, see_through(color::PAGE, 0.45));
        c.round(area.inset(-c.k.floor().max(1.0)), 6.0, color::FADED);
        c.round(area, 6.0, color::BAR);
        self.add(area, Spot::Sheet, "");

        let line = Rect::new(area.x + c.u(14.0), area.y, area.w - c.u(28.0), head);

        let title = match (sheet.offer, s.wanted()) {
            (Offer::Ends, _) => format!("Select from {:#x} to", s.selected().map_or(s.memory.cursor, |w| w.0)),
            (_, Some((_, length))) if s.page != Page::Memory && s.selected().is_none() => {
                format!("Extract all {} as", size_text(length))
            }
            (_, Some((start, length))) => format!("Extract {} from {start:#x} as", size_text(length)),
            _ => return,
        };
        c.text(&title, line, Font::Heading, color::HEADING, Align::Left);
        if let Some(thing) = s.examined.thing.as_ref().filter(|_| s.page == Page::Memory) {
            let taken = c.measure(&title, Font::Heading) + c.u(16.0);
            let room = Rect { x: line.x + taken, w: (line.w - taken).max(0.0), ..line };
            self.text_right(&thing.what, room, Font::Small, color::MUTED);
        }
        for (line, (index, spot)) in offers.into_iter().enumerate().skip(sheet.first).take(visible).enumerate() {
            let area = Rect::new(area.x + pad, area.y + head + row * line as f32, area.w - 2.0 * pad, row);
            let copy = match &spot {
                Spot::Extract(form) if form.is_text() => Some(Spot::Copy(*form)),
                _ => None,
            };
            if self.is_hot(&spot) || copy.as_ref().is_some_and(|s| self.is_hot(s)) {
                c.round(area, 4.0, color::HOVER);
            } else if index == sheet.picked {
                c.round(area, 4.0, color::TAB);
            }
            let line = Rect::new(area.x + c.u(8.0), area.y, area.w - c.u(16.0), row);
            self.add(area, spot.clone(), "");
            let (label, detail) = match &spot {
                Spot::Extract(form) => (form.about().label.to_owned(), form.about().about.to_owned()),
                Spot::End(index) => {
                    let end = &s.examined.ends[*index];
                    let last = end.start + (end.length - 1);
                    (end.what.clone(), format!("{}, {last:#x}", size_text(end.length)))
                }
                _ => ("Another Place...".into(), "An address or a length".into()),
            };
            if sheet.offer == Offer::Ends {
                let w = c.measure(&detail, Font::Normal);
                self.text_right(&detail, line, Font::Normal, color::MUTED);
                c.text(&label, Rect { w: line.w - w - c.u(12.0), ..line }, Font::Normal, color::TEXT, Align::Left);
                continue;
            }
            let name = c.u(116.0);
            c.text(&label, Rect { w: name, ..line }, Font::Bold, color::TEXT, Align::Left);
            let chip = c.u(52.0);
            let room = line.w - name - if copy.is_some() { chip + c.u(8.0) } else { 0.0 };
            c.text(&detail, Rect::new(line.x + name, line.y, room, row), Font::Normal, color::MUTED, Align::Left);
            if let Some(copy) = copy {
                let place = Rect::new(line.right() - chip, line.y + c.u(5.0), chip, row - c.u(10.0));
                self.chip(place, "Copy", false, Some(copy), "Put it on the clipboard");
            }
        }
    }
}
