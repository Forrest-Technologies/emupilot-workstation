//! The page with the programs that run in the guest, what one has in memory, and what it has unpacked.

use super::*;
use crate::inspector::extract::{Offer, Sheet};

const UNPACK: &str = "Save what this program unpacks into memory, as a file that other tools open";

/// Left edges of the columns and their headings.
type Columns = [(&'static str, f32); 4];

impl Painter<'_> {
    pub(super) fn programs(&self, r: Rect) {
        let (c, s) = (self.c, self.s);
        let Some(sheet) = s.sheet else {
            // Only a problem or a guest that has just begun leads here, or it is still being looked for.
            let line = Rect::new(r.x, r.y + (r.h / 2.0 - c.u(50.0)).max(0.0).floor(), r.w, c.u(24.0));
            let (title, text) = match s.halted {
                false => ("Looking for programs...", "The first time, finding out what system this is takes a moment."),
                true => ("No programs were found", "The guest may still be starting. The reason is below."),
            };
            c.text(title, line, Font::Heading, color::HEADING, Align::Center);
            let line = Rect { y: line.bottom(), ..line };
            c.text(text, line, Font::Normal, color::MUTED, Align::Center);
            if s.halted {
                let label = "Look Again";
                let mut x = (r.x + (r.w - self.button_width(None, label)) / 2.0).floor();
                self.button(
                    &mut x,
                    line.bottom() + c.u(12.0),
                    None,
                    label,
                    Spot::Refresh,
                    "Look for programs again (F5)",
                );
            }
            return;
        };
        let top = Rect { h: c.u(28.0), ..r };
        let (title, about, buttons): (String, String, Vec<(&str, Spot, &str)>) = self.words(sheet);
        let widths = buttons.iter().map(|b| self.button_width(None, b.0) + c.u(6.0));
        let left = r.right() + c.u(6.0) - widths.sum::<f32>();
        let mut x = left;
        for (label, spot, tip) in buttons {
            self.button(&mut x, top.y, None, label, spot, tip);
        }
        let area = Rect { w: (left - c.u(12.0) - r.x).max(0.0), ..top };
        c.text(&title, area, Font::Heading, color::HEADING, Align::Left);
        let line = Rect::new(r.x, top.bottom() + c.u(4.0), r.w, c.u(20.0));
        c.text(&about, line, Font::Normal, color::MUTED, Align::Left);

        let (row, y) = (c.u(34.0), line.bottom() + c.u(12.0));
        let columns = self.columns(sheet.offer, r.w);
        for (label, x) in columns {
            let area = Rect::new(r.x + x, y, (r.w - x).max(0.0), c.u(22.0));
            c.text(label, area, Font::Small, color::FADED, Align::Left);
        }
        let y = y + c.u(22.0);
        c.fill(Rect::new(r.x, y, r.w, c.k.floor().max(1.0)), color::LINE);
        let rows = Rect::new(r.x, y + c.u(4.0), r.w, (r.bottom() - y - c.u(4.0)).max(row));
        self.program_rows(sheet, rows, row, columns);
    }

    /// The title, what one can do here, and the buttons next to that.
    fn words(&self, sheet: Sheet) -> (String, String, Vec<(&'static str, Spot, &'static str)>) {
        let programs = &self.s.programs;
        let back = ("All Programs", Spot::Programs, "Go back to the list (Esc)");
        match sheet.offer {
            Offer::Images => {
                let name = programs.chosen.as_ref().map_or("", |p| p.name.as_str());
                let about = "Click one to look at its bytes. Save writes it to a file that other tools open.";
                let title = format!("What {name} has in memory");
                let mut buttons = vec![back];
                if let Some(program) = programs.chosen.as_ref().filter(|p| p.table().is_some() || p.part.is_some()) {
                    let path = format!("programs/{}/footprint", program.key());
                    buttons.push((
                        "Footprint",
                        Spot::Visit(path),
                        "Measure mapped memory and compare it with a baseline",
                    ));
                }
                buttons.push(("Unpack", Spot::Unpack(None), UNPACK));
                (title, about.into(), buttons)
            }
            Offer::Kept => {
                let unpacked = programs.unpacked.as_ref();
                let name = unpacked.map_or("", |u| u.program.name.as_str());
                let folder = unpacked.and_then(|u| u.kept.first()?.file.parent());
                let about = folder.map(|f| format!("Saved in {}", f.display())).unwrap_or_default();
                (format!("What {name} has unpacked"), about, vec![back])
            }
            _ => {
                let what = "Click a program to see what it has in memory, or unpack one that hides its code.";
                let about = match programs.system.name {
                    name if programs.system.is_familiar() => format!("{name}. {what}"),
                    _ => what.to_owned(),
                };
                let tip = "Wait until a program starts, and save what it unpacks. That shows where it really begins";
                let count = programs.list().len();
                let title = if count == 0 { "Programs".to_owned() } else { format!("Programs ({count})") };
                (title, about, vec![("Unpack When It Starts...", Spot::UnpackLater, tip)])
            }
        }
    }

    fn columns(&self, offer: Offer, w: f32) -> Columns {
        let u = |x: f32| self.c.u(x);
        match offer {
            Offer::Programs => [("Name", u(10.0)), ("Number", u(210.0)), ("Started with", u(320.0)), ("", w)],
            _ => {
                let what = if offer == Offer::Images { "What it is" } else { "File" };
                [(what, u(10.0)), ("Address", w - u(480.0)), ("Size", w - u(340.0)), ("", w - u(260.0))]
            }
        }
    }

    fn program_rows(&self, sheet: Sheet, r: Rect, row: f32, columns: Columns) {
        let (c, s) = (self.c, self.s);
        let count = s.offers().len();
        let visible = ((r.h / row) as usize).clamp(1, count.max(1));
        self.i.sheet_rows.set(visible);
        if count == 0 {
            let text = match sheet.offer {
                Offer::Programs => "No program was recognized. The guest may still be starting.",
                _ => "Nothing was recognized.",
            };
            return c.text(text, Rect { h: row, ..r }, Font::Normal, color::MUTED, Align::Left);
        }
        let is_long = count > visible;
        let first = sheet.first.min(count - visible);
        for index in first..first + visible {
            let room = if is_long { c.u(12.0) } else { 0.0 };
            let area = Rect::new(r.x, r.y + row * (index - first) as f32, r.w - room, row - c.u(2.0));
            let (spot, tip, label, button, more) = match sheet.offer {
                Offer::Programs => {
                    (Spot::Images(index), "Show what it has in memory", "Unpack", Spot::Unpack(Some(index)), UNPACK)
                }
                Offer::Images => {
                    let tip = "Show its bytes, selected and ready to extract";
                    (Spot::Image(index), tip, "Save...", Spot::SaveImage(index), "Save it as a file")
                }
                _ => (Spot::Reveal(index), "", "Show in Folder", Spot::Reveal(index), "Show this file in its folder"),
            };
            if self.is_hot(&spot) || self.is_hot(&button) {
                c.round(area, 4.0, color::BAR);
            } else if index == sheet.picked {
                c.round(area, 4.0, see_through(color::BAR, 0.6));
            }
            self.add(area, spot, tip);
            let w = self.button_width(None, label);
            let mut x = area.right() - w - c.u(4.0);
            let end = x - c.u(10.0);
            self.button(&mut x, area.y + ((area.h - c.u(28.0)) / 2.0).floor(), None, label, button, more);
            self.row(sheet.offer, index, area, end, columns);
        }
        if is_long {
            // Shows how much there is. The wheel and the keys move it.
            let track = Rect::new(r.right() - c.u(5.0), r.y, c.u(4.0), row * visible as f32);
            c.round(track, 2.0, color::TAB);
            let h = (track.h * visible as f32 / count as f32).max(c.u(16.0));
            let y = track.y + (track.h - h) * first as f32 / (count - visible) as f32;
            c.round(Rect { y, h, ..track }, 2.0, color::FADED);
        }
        let notes = s.programs.unpacked.as_ref().filter(|_| sheet.offer == Offer::Kept).and_then(|u| u.kept.first());
        let y = r.y + row * visible as f32 + c.u(10.0);
        if let Some(kept) = notes.filter(|k| !k.notes.is_empty() && y < r.bottom()) {
            let area = Rect::new(r.x + c.u(10.0), y, r.w - c.u(20.0), r.bottom() - y);
            c.text(&kept.notes.join("\n"), area, Font::Normal, color::MUTED, Align::Wrap);
        }
    }

    /// The words of a row, which end before `end`.
    fn row(&self, offer: Offer, index: usize, area: Rect, end: f32, columns: Columns) {
        let (c, programs) = (self.c, &self.s.programs);
        let left = |n: usize| self.row_left(area, columns, n);
        let put = |n: usize, right: f32, text: &str, font: Font, shade: Color| {
            let place = Rect::new(left(n), area.y, (right - c.u(10.0) - left(n)).max(0.0), area.h);
            c.text(text, place, font, shade, Align::Left);
        };
        match offer {
            Offer::Programs => {
                let Some(program) = programs.list().get(index) else { return };
                put(0, left(1), &program.name, Font::Bold, color::TEXT);
                put(1, left(2), &program.key(), Font::Normal, color::MUTED);
                let mut end = end;
                if let Some(cpu) = program.cpu {
                    let text = format!("on CPU {cpu}");
                    let w = c.measure(&text, Font::Small);
                    end -= w + c.u(10.0);
                    c.text(&text, Rect::new(end, area.y, w, area.h), Font::Small, color::ACCENT, Align::Left);
                }
                put(2, end, &program.command, Font::Normal, color::MUTED);
            }
            Offer::Images => {
                let Some(image) = programs.images.get(index) else { return };
                put(0, left(1), &image.thing.what, Font::Bold, color::TEXT);
                put(1, left(2), &format!("{:#x}", image.thing.start), Font::Normal, color::MUTED);
                put(2, left(3), &size_text(image.thing.length), Font::Normal, color::MUTED);
                put(3, end, if image.is_made { "made in memory" } else { "" }, Font::Normal, color::ACCENT);
            }
            _ => {
                let Some(kept) = programs.unpacked.as_ref().and_then(|u| u.kept.get(index)) else { return };
                let name = kept.file.file_name().unwrap_or_default().to_string_lossy();
                put(0, left(1), &name, Font::Bold, color::TEXT);
                put(1, left(2), &format!("{:#x}", kept.start), Font::Normal, color::MUTED);
                put(2, left(3), &size_text(kept.length), Font::Normal, color::MUTED);
            }
        }
    }

    fn row_left(&self, area: Rect, columns: Columns, n: usize) -> f32 {
        area.x + columns[n].1
    }
}
