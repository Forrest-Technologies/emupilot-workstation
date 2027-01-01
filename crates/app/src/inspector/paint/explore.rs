//! The pages that show the machine in words.

use emupilot_core::hardware::atlas::{Change, Entry, Field, Place};

use super::{GLOW, Painter, RED, see_through};
use crate::gfx::{Align, Color, Font, Rect};
use crate::icons::Icon;
use crate::inspector::explore::crumbs;
use crate::inspector::{Grid, Spot};
use crate::surface::{Target, color};

/// Values that fit next to each other as buttons.
const MOST_CHOICES: usize = 6;

fn longest<'t>(texts: impl Iterator<Item = &'t str>, least: usize, most: usize) -> f32 {
    texts.map(|t| t.chars().count()).max().unwrap_or(0).clamp(least, most) as f32
}

/// The field that each bit belongs to, from the lowest.
fn owners(place: &Place, width: u32) -> Vec<Option<usize>> {
    let mut all = vec![None; width as usize];
    for (index, field) in place.fields.iter().enumerate() {
        for (from, count) in field.bits() {
            (from..(from + count).min(width)).for_each(|bit| all[bit as usize] = Some(index));
        }
    }
    all
}

fn time_of(change: &Change) -> String {
    let time = time::OffsetDateTime::from(change.when).to_offset(crate::win::local_time().offset());
    format!("{:02}:{:02}:{:02}", time.hour(), time.minute(), time.second())
}

fn from_to(was: &str, now: &str) -> String {
    match was {
        "" => format!("to {now}"),
        _ => format!("{was}  \u{2192}  {now}"),
    }
}

impl Painter<'_> {
    pub(super) fn explore(&self, r: Rect) {
        let (c, e) = (self.c, &self.s.explorer);
        // The wheel moves the fields left of this, and places inside right of it.
        self.i.grid.set(Grid { area: Rect::new(c.width, 0.0, 0.0, 0.0), ..Grid::default() });
        self.i.most.set(0);
        self.i.most_inside.set(0);
        self.i.other_rows.set(1);
        self.way(Rect { h: c.u(28.0), ..r });
        let mut y = r.y + c.u(28.0) + c.u(12.0);
        let Some(place) = &e.place else {
            let (text, shade) = match e.problem.as_str() {
                "" => ("Looking...", color::MUTED),
                problem => (problem, RED),
            };
            return c.text(text, Rect::new(r.x, y, r.w, c.u(80.0)), Font::Normal, shade, Align::Wrap);
        };

        let last = place.path.rsplit('/').next().filter(|p| !p.is_empty()).unwrap_or("The Machine");
        let title = if place.title.is_empty() { last } else { &place.title };
        let mut line = Rect::new(r.x, y, r.w, c.u(24.0));
        if let Some((raw, width)) = place.raw {
            let digits = width.div_ceil(4) as usize;
            let w = self.cell() * (digits + 2) as f32;
            self.mono(&format!("{raw:#0w$x}", w = digits + 2), r.right() - w, y, line.h, color::MUTED);
            line.w -= w + c.u(12.0);
        }
        y = self.title(line, title);
        y += self.paragraph(&place.about, Rect { y, ..r }, color::MUTED);
        for note in place.notes.iter().take(3) {
            y += self.paragraph(note, Rect { y, ..r }, color::FADED);
        }
        y += self.paragraph(&e.coverage, Rect { y, ..r }, color::HEADING);
        y = self.offers(place, Rect::new(r.x, y, r.w, c.u(28.0)));
        if let Some((raw, width)) = place.raw.filter(|_| place.fields.iter().any(|f| !f.bits().is_empty())) {
            y = self.bits(place, raw, width, Rect { y: y + c.u(8.0), ..r });
        }
        y += c.u(10.0);

        let mut bottom = r.bottom();
        if let Some(field) = e.field() {
            let h = c.u(98.0);
            bottom -= h;
            self.detail(field, Rect::new(r.x, bottom, r.w, h));
            bottom -= c.u(8.0);
        }
        let body = Rect::new(r.x, y, r.w, bottom - y);
        let row = c.u(24.0);
        let (fields, inside) = (place.fields.len(), place.inside.len());
        let needed = row * fields as f32 + c.u(38.0) + row * inside.min(4) as f32;
        if fields == 0 {
            self.entries(&place.inside, body);
        } else if inside == 0 {
            self.fields(place, body);
        } else if needed <= body.h {
            // One above the other leaves the most room for words.
            let h = row * fields as f32;
            self.fields(place, Rect { h, ..body });
            let top = self.title(Rect { y: body.y + h + c.u(10.0), ..body }, "Inside") + c.u(4.0);
            self.entries(&place.inside, Rect::new(body.x, top, body.w, body.bottom() - top));
            self.i.grid.set(Grid::default());
        } else {
            let left = (body.w * 0.6).round();
            self.fields(place, Rect { w: left, ..body });
            let x = body.x + left + c.u(20.0);
            let top = self.title(Rect { x, w: body.right() - x, ..body }, "Inside") + c.u(4.0);
            let area = Rect::new(x, top, body.right() - x, body.bottom() - top);
            self.entries(&place.inside, area);
            self.i.grid.set(Grid { area, ..Grid::default() });
        }
    }

    /// Text that breaks into as many lines as it needs, up to three. Returns the height.
    fn paragraph(&self, text: &str, r: Rect, shade: Color) -> f32 {
        let c = self.c;
        if text.is_empty() {
            return 0.0;
        }
        let lines = (c.measure(text, Font::Normal) / (r.w * 0.95)).ceil().clamp(1.0, 3.0);
        let area = Rect { h: c.u(19.0) * lines + c.u(2.0), ..r };
        c.text(text, area, Font::Normal, shade, if lines > 1.0 { Align::Wrap } else { Align::Left });
        area.h
    }

    /// Where the user is, and the ways to somewhere else.
    fn way(&self, r: Rect) {
        let (c, e) = (self.c, &self.s.explorer);
        let mut x = r.x;
        for (label, spot, tip) in [
            ("\u{2190}", Spot::Back, "Back to where you came from (Backspace)"),
            ("\u{2192}", Spot::Forward, "Forward again (Alt+Right)"),
        ] {
            let is_able = self.s.is_ready() && e.can_go(spot == Spot::Back);
            self.chip(Rect::new(x, r.y, c.u(30.0), r.h), label, false, is_able.then_some(spot), tip);
            x += c.u(34.0);
        }
        let buttons = [
            (None, "Go To...", Spot::GoTo, "Show a register, symbol, address or any other place (Ctrl+G)"),
            (Some(Icon::Search), "Find...", Spot::Find, "Find places, symbols and structures by what they do (Ctrl+F)"),
        ];
        let widths: f32 = buttons.iter().map(|b| self.button_width(b.0, b.1) + c.u(6.0)).sum();
        let end = r.right() - widths;
        let mut at = end + c.u(6.0);
        for (icon, label, spot, tip) in buttons {
            self.button(&mut at, r.y, icon, label, spot, tip);
        }

        x += c.u(8.0);
        let gap = c.u(16.0);
        let mut parts = crumbs(e.path());
        let width = |parts: &[(&str, &str)]| parts.iter().map(|p| c.measure(p.0, Font::Normal) + gap).sum::<f32>();
        let is_cut = width(&parts) > end - x;
        while parts.len() > 1 && width(&parts) > end - x - gap {
            parts.remove(0);
        }
        if is_cut {
            c.text("\u{2026}", Rect::new(x, r.y, gap, r.h), Font::Normal, color::FADED, Align::Left);
            x += gap;
        }
        let count = parts.len();
        for (index, (name, path)) in parts.into_iter().enumerate() {
            let area = Rect::new(x, r.y, (end - x).max(1.0), r.h);
            if index + 1 == count {
                return c.text(name, area, Font::Bold, color::HEADING, Align::Left);
            }
            let w = self.i.surface.link(c, area, name, Target::Inspect(Spot::Visit(path.into())), self.s.is_ready());
            c.text("/", Rect::new(x + w, r.y, gap, r.h), Font::Normal, color::FADED, Align::Center);
            x += w + gap;
        }
    }

    /// What can be done with the place as a whole. Returns where it ends.
    fn offers(&self, place: &Place, r: Rect) -> f32 {
        let mut offers = Vec::new();
        if matches!(place.path.as_str(), "" | "symbols" | "structures") && !place.title.starts_with("Found") {
            offers.push((
                "Teach Names and Structures...",
                Spot::Teach,
                "Learn from a kernel, System.map, output of nm, or structures written as in C",
            ));
            offers.push(("Learn Linux Types", Spot::TeachLinux, "Take them from the memory of a running Linux"));
        }
        if place.fields.iter().any(|f| f.value == "not read") {
            offers.push(("Read Registers", Spot::Touch, "Read this device once, which can change what it does"));
        }
        if let Some(sample) = &place.footprint {
            let pinned = self.s.explorer.has_baseline();
            if !sample.footprint.partial {
                let label = if pinned { "Replace Baseline" } else { "Pin Baseline" };
                offers.push((label, Spot::PinBaseline, "Compare future maps with the addresses mapped now"));
            }
            if pinned {
                offers.push(("Clear Baseline", Spot::ClearBaseline, "Discard the pinned map and stop comparing"));
            }
        }
        if self.s.explorer.memory().is_some() {
            offers.push(("Show Bytes", Spot::Bytes, "Show this place on the Memory page"));
        }
        if offers.is_empty() {
            return r.y;
        }
        let (mut x, y) = (r.x, r.y + self.c.u(8.0));
        for (label, spot, tip) in offers {
            self.button(&mut x, y, None, label, spot, tip);
        }
        y + r.h
    }

    /// Every bit of a number, highest first, to see which of them mean something together.
    fn bits(&self, place: &Place, raw: u128, width: u32, r: Rect) -> f32 {
        let (c, e) = (self.c, &self.s.explorer);
        let owners = owners(place, width);
        let per_line = width.min(64);
        // A gap between every four makes them easier to count.
        let room = r.w / (per_line as f32 + per_line as f32 / 4.0 * 0.35);
        let cell = room.min(c.u(22.0));
        let (h, head) = (c.u(24.0), c.u(15.0));
        let mut y = r.y;
        for line in 0..width.div_ceil(per_line) {
            let top = width - line * per_line;
            for column in 0..per_line.min(top) {
                let bit = top - 1 - column;
                let x = r.x + cell * (column as f32 + (column / 4) as f32 * 0.35);
                let area = Rect::new(x, y + head, cell, h);
                if bit % 4 == 3 || bit.is_multiple_of(8) && cell > c.u(16.0) {
                    let label = Rect::new(x - cell, y, cell * 3.0, head);
                    c.text(&bit.to_string(), label, Font::Small, see_through(color::FADED, 0.7), Align::Center);
                }
                let is_set = raw >> bit & 1 == 1;
                let Some(field) = owners[bit as usize].map(|i| &place.fields[i]) else {
                    let shade = see_through(color::FADED, if is_set { 0.8 } else { 0.35 });
                    c.text(if is_set { "1" } else { "0" }, area, Font::Normal, shade, Align::Center);
                    continue;
                };
                let spot = Spot::Field(field.name.clone());
                let is_chosen = e.chosen.as_ref() == Some(&field.name);
                let fill = if e.planned(&field.name).is_some() {
                    see_through(color::AMBER, 0.35)
                } else if is_chosen {
                    see_through(color::ACCENT, 0.4)
                } else if self.is_hot(&spot) {
                    color::HOVER
                } else {
                    // Neighbors have to look different to tell where one ends.
                    let index = owners[bit as usize].unwrap_or(0);
                    if index.is_multiple_of(2) { color::TAB } else { color::BAR }
                };
                c.fill(Rect { w: cell + 0.5, ..area }, fill);
                let (font, shade) = if is_set { (Font::Bold, color::HEADING) } else { (Font::Normal, color::FADED) };
                c.text(if is_set { "1" } else { "0" }, area, font, shade, Align::Center);
                let meaning = if field.meaning.is_empty() { &field.value } else { &field.meaning };
                self.add(area, spot, format!("{}: {meaning}", field.name));
            }
            y += head + h + c.u(4.0);
        }
        y
    }

    fn glow(&self, area: Rect, key: &str) {
        if let Some(since) = self.s.explorer.lit.get(key) {
            let age = self.now.saturating_duration_since(*since).as_secs_f32() / GLOW.as_secs_f32();
            self.c.round(area, 3.0, see_through(color::ACCENT, 0.35 * (1.0 - age).max(0.0)));
        }
    }

    /// What a place consists of: names, values and what they mean.
    fn fields(&self, place: &Place, r: Rect) {
        let (c, s) = (self.c, self.s);
        let (row, cell) = (c.u(24.0), self.cell());
        let visible = ((r.h / row) as usize).max(1);
        let most = place.fields.len().saturating_sub(visible);
        self.i.most.set(most);
        self.i.other_rows.set(visible);
        let first = s.scroll.min(most);
        let names = longest(place.fields.iter().map(|f| f.name.as_str()), 6, 26) * cell + c.u(14.0);
        let values = longest(place.fields.iter().map(|f| f.value.as_str()), 3, 34) * cell + c.u(14.0);
        let names = names.min(r.w * 0.32);
        let values = values.min(r.w * 0.4);
        for (index, field) in place.fields.iter().enumerate().skip(first).take(visible) {
            let area = Rect::new(r.x, r.y + row * (index - first) as f32, r.w, row - 1.0);
            let spot = Spot::Field(field.name.clone());
            if s.explorer.chosen.as_ref() == Some(&field.name) {
                c.round(area, 3.0, color::TAB);
                c.fill(Rect { w: c.u(3.0), ..area }, color::ACCENT);
            } else if self.is_hot(&spot) {
                c.round(area, 3.0, color::BAR);
            }
            self.glow(area, &field.name);
            let mut x = area.x + c.u(8.0);
            let part = |x: f32, w: f32| Rect::new(x, area.y, w, area.h);
            c.text(&field.name, part(x, names - c.u(8.0)), Font::Mono, color::MUTED, Align::Left);
            x += names;
            let planned = s.explorer.planned(&field.name);
            let (value, shade) = match planned {
                Some(plan) => (plan.now.as_str(), color::AMBER),
                None if field.can_change() => (field.value.as_str(), color::TEXT),
                None => (field.value.as_str(), color::MUTED),
            };
            self.add(area, spot, tip_of(field));
            // The new value comes with its meaning.
            let w = if planned.is_some() { area.right() - x } else { values - c.u(8.0) };
            c.text(value, part(x, w), Font::Mono, shade, Align::Left);
            if planned.is_some() {
                continue;
            }
            x += values;
            let mut end = area.right() - c.u(6.0);
            if let Some(link) = &field.link {
                let w = (c.measure(link, Font::Normal) + 1.0).min((end - x).max(0.0) * 0.55);
                let target = Target::Inspect(Spot::Visit(link.clone()));
                self.i.surface.link(c, part(end - w, w), link, target, s.is_ready());
                end -= w + c.u(10.0);
            }
            if end > x {
                c.text(&field.meaning, part(x, end - x), Font::Normal, color::MUTED, Align::Left);
            }
        }
    }

    /// Places that can be visited from here.
    fn entries(&self, all: &[Entry], r: Rect) {
        let (c, s) = (self.c, self.s);
        let (row, cell) = (c.u(24.0), self.cell());
        let visible = ((r.h / row) as usize).max(1);
        let most = all.len().saturating_sub(visible);
        self.i.most_inside.set(most);
        let first = s.skipped.min(most);
        let names = longest(all.iter().map(|e| e.name.as_str()), 6, 40) * cell + c.u(18.0);
        let names = names.min(r.w * 0.5);
        for (index, entry) in all.iter().enumerate().skip(first).take(visible) {
            let area = Rect::new(r.x, r.y + row * (index - first) as f32, r.w, row - 1.0);
            let spot = Spot::Visit(entry.path.clone());
            let is_hot = self.is_hot(&spot);
            if is_hot {
                c.round(area, 3.0, color::BAR);
            }
            self.glow(area, &entry.path);
            let x = area.x + c.u(8.0);
            let shade = if is_hot { color::HEADING } else { color::LINK };
            c.text(&entry.name, Rect::new(x, area.y, names - c.u(12.0), area.h), Font::Mono, shade, Align::Left);
            // Bytes only line up if all of them are as wide.
            let font = if entry.name.starts_with("+0x") { Font::Mono } else { Font::Normal };
            let x = x + names;
            c.text(&entry.about, Rect::new(x, area.y, area.right() - x, area.h), font, color::MUTED, Align::Left);
            if s.is_ready() {
                self.add(area, spot, entry.path.as_str());
            }
        }
    }

    /// Explains the chosen field, and offers to change it.
    fn detail(&self, field: &Field, r: Rect) {
        let c = self.c;
        c.round(r, 4.0, color::WINDOW);
        let r = Rect::new(r.x + c.u(12.0), r.y + c.u(6.0), r.w - c.u(24.0), r.h - c.u(12.0));
        let name = c.measure(&field.name, Font::Bold);
        let line = Rect { h: c.u(20.0), ..r };
        c.text(&field.name, line, Font::Bold, color::HEADING, Align::Left);
        let says = if field.meaning.is_empty() { &field.value } else { &format!("{}, {}", field.value, field.meaning) };
        let x = r.x + name + c.u(12.0);
        c.text(says, Rect { x, w: r.right() - x, ..line }, Font::Normal, color::TEXT, Align::Left);
        let line = Rect { y: line.bottom(), h: c.u(18.0), ..line };
        let bits = match field.bits()[..] {
            [] => String::new(),
            [(from, 1)] => format!("Bit {from}. "),
            _ => {
                let parts: Vec<_> =
                    field.bits().iter().map(|(from, n)| format!("{} to {from}", from + n - 1)).collect();
                format!("Bits {}. ", parts.join(" and "))
            }
        };
        c.text(&format!("{bits}{}", field.about), line, Font::Small, color::MUTED, Align::Left);
        let line = Rect { y: line.bottom(), ..line };
        let (text, shade) =
            if field.fixed.is_empty() { (&field.risk, color::AMBER) } else { (&field.fixed, color::FADED) };
        c.text(text, line, Font::Small, shade, Align::Left);
        if !field.can_change() {
            return;
        }
        let (mut x, y) = (r.x, r.bottom() - c.u(28.0));
        let choices = field.choices();
        let width: f32 = choices.iter().map(|t| self.button_width(None, t) + c.u(6.0)).sum();
        let own = "Other Value...";
        if choices.len() <= MOST_CHOICES && width + self.button_width(None, own) <= r.w {
            for (index, choice) in choices.iter().enumerate() {
                self.button(&mut x, y, None, choice, Spot::Choice(index), "Prepare this value to be written");
            }
        }
        let label = if x > r.x { own } else { "Change..." };
        self.button(&mut x, y, None, label, Spot::Value, "Enter a number, the name of a symbol, or a word for it");
    }

    // ---- What was changed ----------------------------------------------------------------------------

    pub(super) fn changes(&self, r: Rect) {
        let (c, e) = (self.c, &self.s.explorer);
        let mut x = r.x;
        let tip = "Remember what the processors, page tables and devices are like now";
        self.button(&mut x, r.y, Some(Icon::SnapTake), "Set Mark", Spot::Mark, tip);
        x += c.u(8.0);
        if !e.marks.is_empty() {
            let label = "Different since:";
            let w = c.measure(label, Font::Normal) + c.u(10.0);
            c.text(label, Rect::new(x, r.y, w, c.u(28.0)), Font::Normal, color::MUTED, Align::Left);
            x += w;
        }
        for name in &e.marks {
            let w = c.measure(name, Font::Bold) + c.u(24.0);
            if x + w > r.right() {
                break;
            }
            let is_chosen = e.compared.as_ref().is_some_and(|(n, _)| n == name);
            let spot = self.s.is_ready().then(|| Spot::Compare(name.clone()));
            self.chip(Rect::new(x, r.y, w, c.u(28.0)), name, is_chosen, spot, "Compare the machine with this mark");
            x += w + c.u(6.0);
        }
        let y = r.y + c.u(40.0);
        let body = Rect::new(r.x, y, r.w, r.bottom() - y);
        let Some((mark, all)) = &e.compared else { return self.journal(body) };

        let mut x = r.right() - self.button_width(None, "Show All Changes");
        self.button(
            &mut x,
            y - c.u(2.0),
            None,
            "Show All Changes",
            Spot::AllChanges,
            "Back to what was changed on purpose",
        );
        let top = self.title(body, &format!("Different Since {mark}")) + c.u(8.0);
        if all.is_empty() {
            let line = Rect::new(r.x, top, r.w, c.u(24.0));
            return c.text("Everything is as it was.", line, Font::Normal, color::MUTED, Align::Left);
        }
        self.rows(Rect::new(r.x, top, r.w, r.bottom() - top), all.len(), c.u(42.0), |index, area| {
            let one = &all[index];
            let text = match (&one.was, &one.now) {
                (Some(was), Some(now)) => from_to(was, now),
                (None, Some(now)) => format!("new: {now}"),
                (was, None) => format!("gone: {}", was.as_deref().unwrap_or_default()),
            };
            self.visit_line(&one.path, area);
            let line = Rect::new(area.x, area.y + c.u(20.0), area.w, c.u(18.0));
            c.text(&text, line, Font::Normal, color::TEXT, Align::Left);
        });
    }

    fn journal(&self, r: Rect) {
        let (c, s) = (self.c, self.s);
        let top = self.title(r, "What Was Changed");
        let line = Rect::new(r.x, top, r.w, c.u(20.0));
        let about = "By people and agents since the machine was powered on, newest first.";
        c.text(about, line, Font::Normal, color::MUTED, Align::Left);
        let top = line.bottom() + c.u(8.0);
        let changes = &s.explorer.changes;
        if changes.is_empty() {
            let line = Rect::new(r.x, top, r.w, c.u(24.0));
            return c.text("Nothing yet.", line, Font::Normal, color::FADED, Align::Left);
        }
        self.rows(Rect::new(r.x, top, r.w, r.bottom() - top), changes.len(), c.u(62.0), |index, area| {
            let one = &changes[index];
            let mut words = area;
            if one.can_undo() {
                let w = self.button_width(None, "Undo");
                let mut x = area.right() - w - c.u(8.0);
                words.w -= w + c.u(20.0);
                self.button(&mut x, area.y + c.u(15.0), None, "Undo", Spot::Undo(one.id), "Put back what was there");
            }
            self.visit_line(&one.path, words);
            let line = Rect::new(words.x, words.y + c.u(20.0), words.w, c.u(18.0));
            let shade = if one.undone_by.is_some() { color::FADED } else { color::TEXT };
            c.text(&from_to(&one.was, &one.now), line, Font::Normal, shade, Align::Left);
            let why = if one.why.is_empty() { String::new() } else { format!(": {}", one.why) };
            let undone = one.undone_by.map(|id| format!("  (undone by change {id})")).unwrap_or_default();
            let text = format!("{}  {}  {}{why}{undone}", one.id, time_of(one), one.who);
            c.text(&text, Rect { y: line.bottom(), ..line }, Font::Small, color::MUTED, Align::Left);
        });
    }

    fn visit_line(&self, path: &str, area: Rect) {
        let line = Rect { h: self.c.u(20.0), ..area };
        self.i.surface.link(self.c, line, path, Target::Inspect(Spot::Visit(path.into())), self.s.is_ready());
    }

    /// Rows that scroll, each painted by `paint`.
    fn rows(&self, r: Rect, count: usize, row: f32, paint: impl Fn(usize, Rect)) {
        let visible = ((r.h / row) as usize).max(1);
        let most = count.saturating_sub(visible);
        self.i.most.set(most);
        let first = self.s.scroll.min(most);
        for index in first..(first + visible).min(count) {
            let area = Rect::new(r.x, r.y + row * (index - first) as f32, r.w, row);
            self.c.fill(Rect { h: 1.0, ..area }, see_through(color::LINE, 0.6));
            paint(index, Rect { y: area.y + self.c.u(1.0), ..area });
        }
    }
}

/// All there is to know about a field in a few lines.
fn tip_of(field: &Field) -> String {
    let parts = [&field.about, &field.risk, &field.fixed].map(|t| t.as_str());
    parts.into_iter().filter(|t| !t.is_empty()).collect::<Vec<_>>().join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn columns_are_as_wide_as_what_is_in_them() {
        assert_eq!(longest(["a", "four"].into_iter(), 3, 10), 4.0);
        assert_eq!(longest(["a"].into_iter(), 3, 10), 3.0);
        assert_eq!(longest(["a very long name"].into_iter(), 3, 10), 10.0);
    }

    #[test]
    fn unknown_values_are_not_shown_as_empty() {
        assert_eq!(from_to("", "1"), "to 1");
        assert!(from_to("0", "1").starts_with("0 "));
    }
}
