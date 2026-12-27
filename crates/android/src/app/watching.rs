//! What agents do, for whoever holds the device: a line on every screen while one works, the question before something
//! changes, and a list of all that happened.

use super::{
    AMBER, Action, App, Choice, DIM, LINE, Look, MINT, PANEL, Painter, Pick, RAISED, RED, Screen, Scroller, Sheet, TEXT,
};
use crate::{
    canvas::{Align, Rect},
    watch::{Answer, Care, Grant, Outcome, Question, Step},
};
use std::time::Duration;

/// What can be done about agents.
#[derive(Clone, Debug, PartialEq)]
pub enum Oversee {
    /// Shows what they did.
    Show,
    /// Nobody but the person changes anything from now on, or agents may again.
    Take(bool),
    Answer(u64, Answer),
    /// Shows a question again that was put aside.
    Look(u64),
    Stop(u64),
    /// Shows all of a step.
    Step(u64),
    Forget(usize),
    Care(Care),
    /// Copies what was written down about them.
    Record,
}

/// A finger that comes down where a question appears a moment later does not answer it.
const TOO_SOON: Duration = Duration::from_millis(600);

fn does(what: Oversee) -> Action {
    Action::Agents(what)
}

fn care_label(care: Care) -> &'static str {
    match care {
        Care::Free => "They just do it",
        Care::Ask => "They ask first",
        Care::Look => "They only look",
    }
}

/// `3 min ago`
pub(super) fn ago(time: Duration) -> String {
    match time.as_secs() {
        0..10 => "now".into(),
        seconds @ 10..60 => format!("{seconds} s ago"),
        seconds @ 60..3600 => format!("{} min ago", seconds / 60),
        seconds => format!("{} h ago", seconds / 3600),
    }
}

/// How a step went, for the right side of its line.
fn state(step: &Step) -> (String, u32) {
    let ago = |step: &Step| ago((step.began + step.took.unwrap_or_default()).elapsed());
    match &step.outcome {
        Outcome::Running => (format!("{} s", step.began.elapsed().as_secs()), MINT),
        Outcome::Waiting => ("Asks you".into(), AMBER),
        Outcome::Done => (ago(step), DIM),
        Outcome::Failed(_) => (format!("Failed, {}", ago(step)), RED),
        Outcome::Refused => (format!("Not allowed, {}", ago(step)), AMBER),
    }
}

impl App {
    /// Looks for what agents did since the last time.
    pub(super) fn oversee(&mut self, now: Duration) {
        let changes = self.watch.changes();
        // Times go on, also when nothing else does.
        let every = if self.screen == Screen::Activity && self.front.is_none() { 1000 } else { 5000 };
        let is_due = now.saturating_sub(self.overseen.1) > Duration::from_millis(every);
        if changes == self.overseen.0 && !is_due {
            return;
        }
        let is_at_work = self.watch.work().is_some() || self.watch.is_taken();
        self.dirty |= changes != self.overseen.0 || is_at_work || self.shows_work;
        self.overseen = (changes, now);
        let questions = self.watch.questions();
        self.put_aside.retain(|id| questions.iter().any(|q| q.id == *id));
        // It may have been answered from the notification, or its agent hung up.
        if let Some(Sheet::Question(open, _)) = &self.sheet
            && !questions.iter().any(|q| q.id == open.id)
        {
            self.sheet = None;
        }
        if let Some(question) = questions.into_iter().find(|q| !self.put_aside.contains(&q.id))
            && self.sheet.is_none()
            && self.busy.is_none()
        {
            self.show_question(question);
        }
        self.sync_keyboard();
    }

    fn show_question(&mut self, question: Question) {
        self.options = Scroller::default();
        self.touch = None;
        self.sheet = Some(Sheet::Question(Box::new(question), self.now));
    }

    pub(super) fn act_oversee(&mut self, what: Oversee) {
        match what {
            Oversee::Show => {
                (self.sheet, self.screen, self.front, self.list.by) = (None, Screen::Activity, None, 0.0);
            }
            Oversee::Take(taken) => {
                self.watch.take(taken);
                if matches!(self.sheet, Some(Sheet::Question(..))) {
                    self.sheet = None;
                }
                self.say(if taken {
                    "Agents can look, but change nothing until you hand back."
                } else {
                    "Agents may go on."
                });
            }
            Oversee::Answer(id, answer) => {
                if let Some(Sheet::Question(_, since)) = &self.sheet
                    && self.now.saturating_sub(*since) < TOO_SOON
                {
                    return;
                }
                self.sheet = None;
                if !self.watch.answer(id, answer) {
                    self.say("It no longer waits for that.");
                }
            }
            Oversee::Look(id) => {
                self.put_aside.retain(|other| *other != id);
                if let Some(question) = self.watch.questions().into_iter().find(|q| q.id == id) {
                    self.show_question(question);
                }
            }
            Oversee::Stop(id) => {
                self.watch.stop(id);
                self.say("It ends as soon as it notices.");
            }
            Oversee::Step(id) => {
                let Some(step) = self.watch.steps().into_iter().find(|step| step.id == id) else { return };
                let place = if step.place.is_empty() { String::new() } else { format!(" ({})", step.place) };
                let mut text = format!("{}: {}{place}", step.who.name, step.brief);
                if !step.detail.is_empty() {
                    text += &format!("\n\n{}", step.detail);
                }
                if let Outcome::Failed(why) = &step.outcome {
                    text += &format!("\n\nIt failed: {why}");
                }
                self.message(&step.title, &emupilot_mcp::shortened(&text, 1500));
            }
            Oversee::Forget(at) => {
                if let Some(grant) = self.watch.grants().get(at) {
                    self.watch.forget(grant);
                }
            }
            Oversee::Care(care) => {
                self.sheet = None;
                self.library.settings.care = care;
                self.library.save();
                self.watch.set_care(care);
            }
            Oversee::Record => {
                let record = self.watch.record();
                if record.is_empty() {
                    self.say("Nothing was written down yet.");
                } else {
                    self.commands.push(super::Command::Copy(record));
                    self.say("Copied. It has the last steps of all agents.");
                }
            }
        }
    }

    /// The question is put aside. It stays in the list of what agents do.
    pub(super) fn put_aside(&mut self) {
        if let Some(Sheet::Question(question, _)) = &self.sheet {
            self.put_aside.push(question.id);
            self.say("It still waits. You find it under Agents at work.");
        }
    }

    pub(super) fn pick_care(&self) -> (String, Vec<Choice>) {
        let options = [
            (Care::Ask, "Before something changes, and before they see something private."),
            (Care::Look, "They change nothing, whoever they are."),
            (Care::Free, "Nobody is asked. You still see what they do."),
        ];
        let now = self.library.settings.care;
        let option = |(care, detail): (Care, &str)| {
            let mark = if care == now { "\t" } else { "" };
            (format!("{mark}{}", care_label(care)), detail.to_owned(), does(Oversee::Care(care)))
        };
        ("What may agents do?".into(), options.into_iter().map(option).collect())
    }

    /// The row in the settings of agents.
    pub(super) fn care_row(&self) -> (&'static str, Action) {
        (care_label(self.library.settings.care), Action::Pick(Pick::Care))
    }

    /// A line at the top that says what an agent does, for as long as it does. Gives what is left below it.
    pub(super) fn paint_work(&mut self, p: &mut Painter, area: Rect) -> Rect {
        let (work, taken) = (self.watch.work(), self.watch.is_taken());
        self.shows_work = work.is_some() || taken;
        if !self.shows_work {
            return area;
        }
        let bar = Rect::new(area.x, area.y, area.w, p.u(38.0));
        p.c.fill(bar, PANEL);
        p.c.fill(Rect::new(bar.x, bar.bottom() - 1, bar.w, 1), LINE);
        let (label, look) = if taken { ("Hand back", Look::Primary) } else { ("Take control", Look::Plain) };
        let wide = p.c.fonts.width(label, p.u(12.5)) + p.u(24.0);
        let button = Rect::new(bar.right() - wide - p.u(6.0), bar.y + p.u(4.0), wide, bar.h - p.u(8.0));
        let text = Rect::new(bar.x + p.u(30.0), bar.y, button.x - bar.x - p.u(38.0), bar.h);
        let all = Rect::new(bar.x, bar.y, button.x - bar.x, bar.h);
        if p.is_pressed(all) {
            p.c.fill(all, RAISED);
        }
        let (said, color) = match (&work, taken) {
            (_, true) => ("You have control. Agents only look.".to_owned(), AMBER),
            (Some(work), _) if work.asks => (format!("{} asks you: {}", work.who, work.what), AMBER),
            (Some(work), _) => (format!("{}: {}", work.who, work.what), MINT),
            _ => return area,
        };
        let dot = p.u(8.0);
        p.c.round(Rect::new(bar.x + p.u(14.0), bar.y + (bar.h - dot) / 2, dot, dot), dot, color);
        p.c.text(&said, text, p.u(12.5), TEXT, Align::Left);
        p.hit(all, does(Oversee::Show));
        p.button(button, label, look, does(Oversee::Take(!taken)));
        Rect::new(area.x, bar.bottom(), area.w, area.h - bar.h)
    }

    pub(super) fn paint_activity(&mut self, p: &mut Painter, area: Rect) {
        let taken = self.watch.is_taken();
        let (label, look) = if taken { ("Hand back", Look::Primary) } else { ("Take control", Look::Plain) };
        // While an agent works, the line at the top has that button already.
        let take = (!self.shows_work).then_some((label, look, does(Oversee::Take(!taken))));
        let buttons = take.into_iter().chain([("Copy", Look::Plain, does(Oversee::Record))]).collect();
        let place = p.header(area, "Agents at work", true, buttons);
        let pad = p.u(16.0);
        let (questions, grants, steps) = (self.watch.questions(), self.watch.grants(), self.watch.steps());
        Self::scrolled(p, &mut self.list, place, |p, at| {
            let mut y = at.y + p.u(4.0);
            let inner = Rect::new(at.x + pad, y, at.w - 2 * pad, 0);
            for question in &questions {
                let r = Rect::new(inner.x, y, inner.w, p.u(76.0));
                let detail = &question.wish.detail;
                let line = detail.lines().next().unwrap_or("It wants to know something that belongs to you.");
                let waits = if question.steps.is_empty() { "It was told to come again" } else { "It waits for you" };
                let look = does(Oversee::Look(question.id));
                let button = ("Answer", Look::Primary, look.clone());
                let name = format!("{}: {}", question.who.name, question.wish.label);
                p.card(r, &name, line, (waits, AMBER), look, button);
                y += r.h + p.u(10.0);
            }
            let title = |p: &mut Painter, y: &mut i32, text: &str| {
                p.c.text(text, Rect::new(inner.x, *y, inner.w, p.u(34.0)), p.u(13.5), DIM, Align::Left);
                *y += p.u(34.0);
            };
            if !grants.is_empty() {
                title(p, &mut y, "Allowed until EmuPilot closes");
                for (i, Grant { who, label, .. }) in grants.iter().enumerate() {
                    let forget = Action::Confirm {
                        title: "Ask again from now on?".into(),
                        text: format!("{} may do this without a question now: {label}.", who.name),
                        yes: "Ask again".into(),
                        action: Box::new(does(Oversee::Forget(i))),
                    };
                    p.row(Rect::new(at.x, y, at.w, p.u(52.0)), &who.name, label, Some(forget));
                    y += p.u(52.0);
                }
                y += p.u(8.0);
            }
            if !steps.is_empty() {
                title(p, &mut y, "What they did");
            }
            let line = p.u(64.0);
            for step in &steps {
                let r = Rect::new(at.x, y, at.w, line);
                y += line;
                if r.both(place).h <= 0 {
                    continue;
                }
                if p.is_pressed(r) {
                    p.c.fill(r.both(place), RAISED);
                }
                p.c.fill(Rect::new(inner.x, r.bottom() - 1, inner.w, 1), LINE);
                p.hit(r, does(Oversee::Step(step.id)));
                let mut right = inner.right();
                if !step.is_over() {
                    let stop = Rect::new(right - p.u(64.0), r.y + p.u(14.0), p.u(64.0), p.u(36.0));
                    p.button(stop, "Stop", Look::Danger, does(Oversee::Stop(step.id)));
                    right = stop.x - p.u(10.0);
                }
                let (state, color) = state(step);
                let wide = p.c.fonts.width(&state, p.u(12.0)) + p.u(4.0);
                let state_at = Rect::new(right - wide, r.y + p.u(8.0), wide, p.u(24.0));
                p.c.text(&state, state_at, p.u(12.0), color, Align::Right);
                let what = if step.brief.is_empty() { &step.title } else { &step.brief };
                let name = Rect::new(inner.x, r.y + p.u(8.0), state_at.x - inner.x - p.u(8.0), p.u(24.0));
                p.c.text(what, name, p.u(14.5), TEXT, Align::Left);
                let place = if step.place.is_empty() { String::new() } else { format!("  ·  {}", step.place) };
                let below = format!("{}{place}  ·  {}", step.who.name, step.title);
                p.c.text(
                    &below,
                    Rect::new(inner.x, name.bottom(), right - inner.x, p.u(20.0)),
                    p.u(12.0),
                    DIM,
                    Align::Left,
                );
            }
            let text = if steps.is_empty() {
                "Agents that use this device appear here with everything they do. While one works, a line at the top of \
                 every screen says so, and its button keeps all of them from changing anything."
            } else {
                "This is what agents do with the tools of EmuPilot. A program that one of them has started can do more \
                 without them, as every program in a space can."
            };
            y += p.c.paragraph(text, Rect::new(inner.x, y + p.u(14.0), inner.w, p.u(200.0)), p.u(12.5), DIM);
            y + p.u(34.0) - at.y
        });
    }

    /// Asks whether an agent may do something. All of what it wants is there, and moves below a finger if it is long.
    pub(super) fn paint_question(p: &mut Painter, options: &mut Scroller, area: Rect, question: &Question) {
        let Question { id, who, wish, steps, .. } = question;
        let pad = p.u(18.0);
        let wide = area.w.min(p.u(560.0));
        let inner = wide - 2 * pad;
        let from = match (who.outside, steps.is_empty()) {
            (_, true) => "It no longer waits, and was told to come again. Your answer holds for ten minutes.",
            (true, _) => "It came over HTTP with your token. The name is what it calls itself.",
            (false, _) => "It is a program in a space here. The name is what it calls itself.",
        };
        let (size, small) = (p.u(14.0), p.u(12.5));
        let lines = |p: &mut Painter, text: &str, size: i32, wide: i32| {
            if text.is_empty() { 0 } else { p.c.fonts.wrap(text, size, wide).len() as i32 * size * 3 / 2 }
        };
        let (head, label_high) = (p.u(46.0), lines(p, &wish.label, p.u(15.0), inner));
        let edge = p.u(10.0);
        let detail_high = lines(p, &wish.detail, size, inner - 2 * edge) + 2 * edge;
        let from_high = lines(p, from, small, inner);
        // Allow and Don't, then the two that hold for longer. What cannot be undone has only the first.
        let is_final = wish.stakes == emupilot_mcp::Stakes::Final;
        let below = p.u(12.0) + from_high + p.u(12.0) + p.u(52.0) + if is_final { 0 } else { p.u(48.0) } + p.u(62.0);
        let room = area.h - p.u(16.0) - head - label_high - p.u(8.0) - below;
        let detail_high = if wish.detail.is_empty() { 0 } else { detail_high.min(room.max(p.u(60.0))) };
        let high = head + label_high + p.u(8.0) + detail_high + below;
        let panel = Rect::new(area.x + (area.w - wide) / 2, area.bottom() - high, wide, high);
        p.c.round(Rect::new(panel.x, panel.y, panel.w, panel.h + p.u(20.0)), p.u(18.0), PANEL);
        p.hits.push((panel, Action::Nothing));
        let x = panel.x + pad;
        let mut y = panel.y + p.u(6.0);
        p.c.text(
            &format!("{} asks:", who.name),
            Rect::new(x, y, inner, head - p.u(6.0)),
            p.u(13.5),
            AMBER,
            Align::Left,
        );
        y = panel.y + head;
        p.c.paragraph(&wish.label, Rect::new(x, y, inner, label_high), p.u(15.0), TEXT);
        y += label_high + p.u(8.0);
        if detail_high > 0 {
            let frame = Rect::new(x, y, inner, detail_high);
            p.c.frame(frame, p.u(8.0), 1, LINE, super::BG);
            Self::scrolled(p, options, frame.inset(edge), |p, at| {
                p.c.paragraph(&wish.detail, Rect::new(at.x, at.y, at.w, i32::MAX / 4), size, MINT)
            });
            y += detail_high;
        }
        y += p.u(12.0);
        p.c.paragraph(from, Rect::new(x, y, inner, from_high), small, DIM);
        y += from_high + p.u(12.0);
        let answer = |answer| does(Oversee::Answer(*id, answer));
        let line = Rect::new(x, y, inner, p.u(52.0));
        p.button(line.column(0, 2).inset(p.u(4.0)), "Don't allow", Look::Danger, answer(Answer::No));
        p.button(line.column(1, 2).inset(p.u(4.0)), "Allow once", Look::Primary, answer(Answer::Once));
        y = line.bottom();
        if !is_final {
            let r = Rect::new(x, y, inner, p.u(48.0)).inset(p.u(4.0));
            p.button(r, "Allow all of this kind until EmuPilot closes", Look::Plain, answer(Answer::Kind));
            y += p.u(48.0);
        }
        // Those that do not say who they are have a name that only fits the beginning of a sentence.
        let name = if who.name == "An agent" { "this agent" } else { &who.name };
        let everything = Action::Confirm {
            title: format!("Let {name} do everything?"),
            text:
                "It is not asked again until EmuPilot closes, whatever it does. You still see all of it, and can take \
                   control."
                    .into(),
            yes: "Allow everything".into(),
            action: Box::new(answer(Answer::All)),
        };
        let label = format!("Let {name} do everything");
        p.button(Rect::new(x, y, inner, p.u(48.0)).inset(p.u(4.0)), &label, Look::Flat, everything);
    }
}
