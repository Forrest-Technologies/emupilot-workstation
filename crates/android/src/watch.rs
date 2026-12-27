//! What agents do on this device, for the person who holds it: they see it while it happens, are asked before something
//! changes, and can take over at any moment.
//!
//! It is a courtesy between that person and agents that use the tools, and no lock. A program that an agent started in a
//! space has the rights of the app, and could do without the tools.

use emupilot_mcp::Stakes;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    collections::VecDeque,
    fs,
    io::Write,
    path::PathBuf,
    sync::{
        Arc, Condvar, Mutex, MutexGuard,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant, SystemTime},
};

/// Agents give up on a tool after a minute at the earliest.
const PATIENCE: Duration = Duration::from_secs(50);
/// What comes in right after somebody refused something does not lead to another question.
const REFUSAL: Duration = Duration::from_secs(20);
/// Agents think for a while between two steps.
const PRESENCE: Duration = Duration::from_secs(45);
/// How long a question stays whose agent no longer waits, and how long the answer to it holds.
const LATER: Duration = Duration::from_secs(600);
const MOST_STEPS: usize = 300;
const LONGEST_LOG: u64 = 1 << 20;

const TAKEN: &str = "The user has taken control of this device for now. You can look at spaces and machines, but not \
                     change anything until they hand it back. Ask them, or try again later.";
const ONLY_LOOK: &str = "The user has decided that agents only look here. Only they can change that, under Agents in \
                         EmuPilot.";
const REFUSED: &str = "The user was asked and does not allow this. Do not try again unless they tell you to.";
/// What an agent hears whose question has no answer yet.
const UNANSWERED: &str = "EmuPilot is asking the user whether you may do this, and they have not answered yet. Tell \
                              them what it is for, then call this again.";

/// What agents may do without a question.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Care {
    Free,
    /// They look, and ask before they change something.
    #[default]
    Ask,
    Look,
}

/// An agent, as far as anybody can tell.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Who {
    /// What it calls itself, which proves nothing.
    pub name: String,
    /// It came over HTTP, with the token.
    pub outside: bool,
    /// It is `on phone` in a space, so whoever typed that knows what they do. Scripts use it as well.
    pub by_hand: bool,
}

/// Something that an agent wants to do.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Wish {
    /// What a permission for all of its kind is for, for this program.
    pub kind: String,
    /// The same for people: `Run a command in a space (debian)`.
    pub label: String,
    /// All that is known about it. Nothing is left out without saying so.
    pub detail: String,
    pub stakes: Stakes,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Outcome {
    /// It goes on.
    Running,
    /// Somebody has to answer first.
    Waiting,
    Done,
    Failed(String),
    Refused,
}

/// One use of a tool.
#[derive(Clone, Debug)]
pub struct Step {
    pub id: u64,
    pub who: Who,
    /// What the tool is called: `Run a command in a space`.
    pub title: String,
    /// The space or the machine it is about.
    pub place: String,
    /// The most important part of what it does, in one line.
    pub brief: String,
    pub detail: String,
    pub began: Instant,
    pub took: Option<Duration>,
    pub outcome: Outcome,
    /// Somebody said yes to this one.
    allowed: bool,
    stop: Arc<AtomicBool>,
}

impl Step {
    pub fn is_over(&self) -> bool {
        self.took.is_some()
    }
}

/// Something that somebody has to decide.
#[derive(Clone, Debug, PartialEq)]
pub struct Question {
    pub id: u64,
    pub who: Who,
    pub wish: Wish,
    /// The steps that wait for the answer. Without any, the agent was told to come again.
    pub steps: Vec<u64>,
    asked: Instant,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Answer {
    Once,
    /// Everything of this kind, until the app closes.
    Kind,
    /// Everything this agent does, until the app closes.
    All,
    No,
}

/// Something that somebody allowed until the app closes.
#[derive(Clone, Debug, PartialEq)]
pub struct Grant {
    pub who: Who,
    /// Nothing for all kinds.
    kind: Option<String>,
    pub label: String,
}

/// What an agent is at right now, for one line on the screen.
#[derive(Clone, Debug, PartialEq)]
pub struct Work {
    pub who: String,
    pub what: String,
    /// It waits for an answer.
    pub asks: bool,
}

#[derive(Default)]
struct State {
    care: Care,
    /// The person wants to be alone with the device.
    taken: bool,
    /// The app is on the screen.
    front: bool,
    steps: VecDeque<Step>,
    questions: Vec<Question>,
    grants: Vec<Grant>,
    /// What was allowed once, after the agent had stopped waiting.
    later: Vec<(Who, Wish, Instant)>,
    refused: Vec<(Who, String, Instant)>,
    asked: u64,
    changes: u64,
}

impl State {
    fn step(&mut self, id: u64) -> Option<&mut Step> {
        self.steps.iter_mut().rev().find(|step| step.id == id)
    }

    /// What is decided without asking anybody. Nothing if somebody has to be asked.
    fn known(&mut self, who: &Who, wish: &Wish, allowed: bool) -> Option<Result<(), &'static str>> {
        if wish.stakes == Stakes::Looks {
            return Some(Ok(()));
        }
        if self.taken {
            return Some(Err(TAKEN));
        }
        if who.by_hand || (self.care == Care::Free) {
            return Some(Ok(()));
        }
        if self.care == Care::Look && wish.stakes != Stakes::Private {
            return Some(Err(ONLY_LOOK));
        }
        let covers = |grant: &Grant| match &grant.kind {
            None => true,
            // What nobody can bring back is asked about every time.
            Some(kind) => *kind == wish.kind && wish.stakes != Stakes::Final,
        };
        if allowed || self.grants.iter().any(|grant| grant.who == *who && covers(grant)) {
            return Some(Ok(()));
        }
        self.later.retain(|(.., since)| since.elapsed() < LATER);
        if let Some(at) = self.later.iter().position(|(whose, what, _)| whose == who && what == wish) {
            self.later.remove(at);
            return Some(Ok(()));
        }
        self.refused.retain(|(.., since)| since.elapsed() < REFUSAL);
        let is_refused = self.refused.iter().any(|(whose, kind, _)| whose == who && *kind == wish.kind);
        is_refused.then_some(Err(REFUSED))
    }

    /// Forgets the questions that nobody has to answer any more.
    fn settle(&mut self) {
        let questions = std::mem::take(&mut self.questions);
        for question in questions {
            let is_old = question.steps.is_empty() && question.asked.elapsed() > LATER;
            if !is_old && self.known(&question.who, &question.wish, false).is_none() {
                self.questions.push(question);
            }
        }
    }
}

/// Knows what agents do and what they may.
#[derive(Default)]
pub struct Watch {
    state: Mutex<State>,
    changed: Condvar,
    /// Where all of it is written down.
    log: Option<PathBuf>,
}

impl Watch {
    pub fn new(care: Care, log: Option<PathBuf>) -> Arc<Self> {
        Arc::new(Self { state: Mutex::new(State { care, ..State::default() }), changed: Condvar::new(), log })
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn change<T>(&self, change: impl FnOnce(&mut State) -> T) -> T {
        let mut state = self.state();
        let result = change(&mut state);
        state.changes += 1;
        drop(state);
        self.changed.notify_all();
        result
    }

    // ---- For agents ----------------------------------------------------------------------------------------

    /// An agent uses a tool from now on. Setting `stop` ends that.
    pub fn begins(&self, id: u64, who: Who, title: &str, input: &Value, stop: Arc<AtomicBool>) {
        let step = Step {
            id,
            who,
            title: title.to_owned(),
            place: place(input),
            brief: brief(input),
            detail: detail(input),
            began: Instant::now(),
            took: None,
            outcome: Outcome::Running,
            allowed: false,
            stop,
        };
        self.change(|state| {
            state.steps.push_back(step);
            while state.steps.len() > MOST_STEPS {
                state.steps.pop_front();
            }
        });
    }

    /// Says more about a step, now that it is known: the machine it is about, and what it does there.
    pub fn says(&self, id: u64, place: &str, what: &str) {
        self.change(|state| {
            if let Some(step) = state.step(id) {
                (step.place, step.brief) = (place.to_owned(), line(what));
            }
        });
    }

    /// Returns when a step may do something, and says why when it may not. Somebody may have to answer that first.
    pub fn permit(&self, id: u64, wish: &Wish) -> Result<(), &'static str> {
        let deadline = Instant::now() + PATIENCE;
        loop {
            let seen = self.changes();
            if let Some(decided) = self.decide(id, wish) {
                return decided;
            }
            let is_stopped = self.state().step(id).is_none_or(|step| step.stop.load(Ordering::SeqCst));
            if is_stopped {
                self.leaves(id, false);
                return Err("Cancelled.");
            }
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                self.leaves(id, true);
                return Err(UNANSWERED);
            }
            // Nobody says when an agent hangs up, so that is looked at now and then.
            self.wait(seen, left.min(Duration::from_millis(250)));
        }
    }

    /// Whether a step may do something. Nothing as long as somebody has to answer that.
    pub(crate) fn decide(&self, id: u64, wish: &Wish) -> Option<Result<(), &'static str>> {
        let mut state = self.state();
        let Some(step) = state.step(id) else {
            // It is from so long ago that nobody can tell any more what it was.
            return Some(if wish.stakes == Stakes::Looks { Ok(()) } else { Err(UNANSWERED) });
        };
        let (who, allowed) = (step.who.clone(), step.allowed);
        let decided = state.known(&who, wish, allowed);
        let step = state.step(id)?;
        let outcome = match &decided {
            None => Outcome::Waiting,
            Some(Ok(())) => {
                step.allowed |= wish.stakes != Stakes::Looks;
                Outcome::Running
            }
            Some(Err(_)) => Outcome::Refused,
        };
        let is_news = step.outcome != outcome;
        step.outcome = outcome;
        if decided.is_none() {
            let known = state.questions.iter_mut().find(|q| q.who == who && q.wish == *wish);
            match known {
                Some(question) if question.steps.contains(&id) => {}
                Some(question) => question.steps.push(id),
                None => {
                    state.asked += 1;
                    let (id, steps) = (state.asked, vec![id]);
                    state.questions.push(Question { id, who, wish: wish.clone(), steps, asked: Instant::now() });
                }
            }
        }
        if is_news {
            state.changes += 1;
            drop(state);
            self.changed.notify_all();
        }
        decided
    }

    /// A step no longer waits for an answer. The question stays if the agent was told to come `again`.
    fn leaves(&self, id: u64, again: bool) {
        self.change(|state| {
            state.questions.retain_mut(|question| {
                if !question.steps.contains(&id) {
                    return true;
                }
                question.steps.retain(|step| *step != id);
                question.asked = Instant::now();
                again || !question.steps.is_empty()
            });
        });
    }

    /// A step is done. `failure` is why it did not work.
    pub fn ended(&self, id: u64, failure: Option<&str>) {
        self.leaves(id, true);
        let step = self.change(|state| {
            let step = state.step(id)?;
            step.took = Some(step.began.elapsed());
            step.outcome = match (&step.outcome, failure) {
                (Outcome::Refused | Outcome::Waiting, Some(_)) => Outcome::Refused,
                (_, Some(why)) => Outcome::Failed(line(why)),
                (_, None) => Outcome::Done,
            };
            Some(step.clone())
        });
        if let Some(step) = step {
            self.write(&step);
        }
    }

    /// Keeps a record for later, when the app was closed in between.
    fn write(&self, step: &Step) {
        let Some(path) = &self.log else { return };
        if fs::metadata(path).is_ok_and(|m| m.len() > LONGEST_LOG) {
            let _ = fs::rename(path, path.with_extension("old.log"));
        }
        let how = match &step.outcome {
            Outcome::Failed(why) => format!("failed: {why}"),
            Outcome::Refused => "not allowed".into(),
            _ => "done".into(),
        };
        let place = if step.place.is_empty() { String::new() } else { format!(" ({})", step.place) };
        let brief = if step.brief.is_empty() { String::new() } else { format!(": {}", step.brief) };
        let (who, title, took) = (&step.who.name, &step.title, step.took.unwrap_or_default().as_secs_f32());
        let text = format!("{}  {who}  {title}{place}{brief}  [{how} after {took:.1} s]", now());
        let text = format!("{}\n", text.replace(char::is_control, " "));
        let file = fs::OpenOptions::new().create(true).append(true).open(path);
        // Agents go on when the storage is full.
        let _ = file.and_then(|mut file| file.write_all(text.as_bytes()));
    }

    // ---- For the person ------------------------------------------------------------------------------------

    /// Goes up whenever there is something else to show.
    pub fn changes(&self) -> u64 {
        self.state().changes
    }

    /// Waits until something changed since `seen`, or for that long.
    pub fn wait(&self, seen: u64, limit: Duration) -> u64 {
        let state = self.state();
        let result = self.changed.wait_timeout_while(state, limit, |state| state.changes == seen);
        result.unwrap_or_else(|e| e.into_inner()).0.changes
    }

    pub fn care(&self) -> Care {
        self.state().care
    }

    /// Changes what is allowed in general. What was allowed or refused before that no longer counts.
    pub fn set_care(&self, care: Care) {
        self.change(|state| {
            state.care = care;
            state.grants.clear();
            state.later.clear();
            state.refused.clear();
            state.settle();
        });
    }

    pub fn is_taken(&self) -> bool {
        self.state().taken
    }

    /// Keeps agents from changing anything, or lets them go on.
    pub fn take(&self, taken: bool) {
        self.change(|state| {
            state.taken = taken;
            // Whatever they waited for is refused now, and they hear why.
            state.settle();
        });
    }

    /// The app is on the screen, or no longer.
    pub fn set_front(&self, front: bool) {
        self.change(|state| state.front = front);
    }

    /// Whether whoever holds the device sees the app, and with it all of this.
    pub fn is_front(&self) -> bool {
        self.state().front
    }

    /// The one to answer first.
    pub fn question(&self) -> Option<Question> {
        let mut state = self.state();
        state.questions.retain(|q| !q.steps.is_empty() || q.asked.elapsed() < LATER);
        state.questions.first().cloned()
    }

    pub fn questions(&self) -> Vec<Question> {
        self.state().questions.clone()
    }

    /// Says whether that question was still open.
    pub fn answer(&self, id: u64, answer: Answer) -> bool {
        self.change(|state| {
            let Some(at) = state.questions.iter().position(|q| q.id == id) else { return false };
            let Question { who, wish, steps, .. } = state.questions.remove(at);
            let grant = |kind, label| Grant { who: who.clone(), kind, label };
            match answer {
                Answer::Once if steps.is_empty() => state.later.push((who, wish, Instant::now())),
                Answer::Once => {
                    for id in steps {
                        if let Some(step) = state.step(id) {
                            step.allowed = true;
                        }
                    }
                }
                Answer::Kind => {
                    let grant = grant(Some(wish.kind.clone()), wish.label.clone());
                    state.grants.push(grant);
                    // This one was asked about, however final it is.
                    steps.iter().for_each(|id| {
                        if let Some(step) = state.step(*id) {
                            step.allowed = true;
                        }
                    });
                }
                Answer::All => {
                    let grant = grant(None, "Everything".into());
                    state.grants.retain(|other| other.who != grant.who);
                    state.grants.push(grant);
                }
                Answer::No => state.refused.push((who, wish.kind, Instant::now())),
            }
            state.settle();
            true
        })
    }

    /// What was allowed until the app closes.
    pub fn grants(&self) -> Vec<Grant> {
        self.state().grants.clone()
    }

    pub fn forget(&self, grant: &Grant) {
        self.change(|state| state.grants.retain(|other| other != grant));
    }

    /// What agents did, the last one first.
    pub fn steps(&self) -> Vec<Step> {
        self.state().steps.iter().rev().cloned().collect()
    }

    /// Ends a step, as far as its tool notices that.
    pub fn stop(&self, id: u64) {
        self.change(|state| {
            if let Some(step) = state.step(id) {
                step.stop.store(true, Ordering::SeqCst);
            }
        });
    }

    /// What an agent does now, or did a moment ago.
    pub fn work(&self) -> Option<Work> {
        let state = self.state();
        let is_there =
            |step: &&Step| !step.who.by_hand && step.took.is_none_or(|took| (step.began + took).elapsed() < PRESENCE);
        // One that waits for an answer matters more than what was begun after it.
        let waits = state.steps.iter().rev().filter(is_there).find(|step| step.outcome == Outcome::Waiting);
        let step = waits.or_else(|| state.steps.iter().rev().find(is_there))?;
        let what = if step.brief.is_empty() { step.title.clone() } else { step.brief.clone() };
        let what = if step.place.is_empty() { what } else { format!("{what} ({})", step.place) };
        Some(Work { who: step.who.name.clone(), what, asks: step.outcome == Outcome::Waiting })
    }

    /// What was written down, as far as somebody would read it.
    pub fn record(&self) -> String {
        const MOST: usize = 64 << 10;
        let text = self.log.as_ref().and_then(|path| fs::read(path).ok()).unwrap_or_default();
        let text = String::from_utf8_lossy(&text[text.len().saturating_sub(MOST)..]).into_owned();
        if text.len() < MOST {
            return text;
        }
        text.split_once('\n').map(|(_, rest)| rest.to_owned()).unwrap_or(text)
    }
}

/// `2026-12-26 14:05:02 UTC`
fn now() -> String {
    let seconds = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).unwrap_or_default().as_secs() as i64;
    let time = time::OffsetDateTime::from_unix_timestamp(seconds).unwrap_or(time::OffsetDateTime::UNIX_EPOCH);
    let (date, clock) = (time.date(), time.time());
    format!("{date} {:02}:{:02}:{:02} UTC", clock.hour(), clock.minute(), clock.second())
}

/// The first line of a text, without what would disturb a list.
fn line(text: &str) -> String {
    const MOST: usize = 200;
    let first = text.trim().lines().next().unwrap_or_default();
    let mut line: String = first.chars().map(|c| if c.is_control() { ' ' } else { c }).take(MOST).collect();
    if line.chars().count() < text.trim().chars().count() {
        line.push('…');
    }
    line
}

/// What the input of a tool says about where it works.
fn place(input: &Value) -> String {
    let place = ["space", "vm", "machine"].iter().find_map(|key| input[*key].as_str());
    line(place.unwrap_or_default())
}

/// Texts that say most about a step, the best ones first.
const MAIN: [&str; 9] = ["command", "path", "what", "key", "source", "title", "name", "action", "program"];
/// Texts that somebody else may read later, who should not learn a password from them.
const QUIET: [&str; 3] = ["text", "input", "base64"];

/// What somebody does with mouse and keyboard, in words: `Left click at 190, 1040`. `None` for anything else.
fn deed(step: &Value, tells_text: bool) -> Option<String> {
    let step = step.as_object()?;
    let action = step.get("action")?.as_str()?.replace('_', " ");
    let mut words =
        action.chars().take(1).flat_map(char::to_uppercase).chain(action.chars().skip(1)).collect::<String>();
    let list = |value: &Value| {
        let numbers = value.as_array()?.iter().map(Value::to_string).collect::<Vec<_>>();
        Some(numbers.join(", "))
    };
    const ORDER: [&str; 3] = ["scroll_direction", "start_coordinate", "coordinate"];
    let known = ORDER.iter().filter_map(|key| step.get_key_value(*key));
    let others = step.iter().filter(|(key, _)| *key != "action" && !ORDER.contains(&key.as_str()));
    for (key, value) in known.chain(others) {
        words += &match (key.as_str(), value) {
            (_, Value::Null) => continue,
            ("text", Value::String(text)) if tells_text => format!(" {text:?}"),
            ("text", Value::String(text)) => format!(" {} characters", text.chars().count()),
            ("scroll_direction", Value::String(to)) => format!(" {to}"),
            ("start_coordinate", at) => format!(" from {}", list(at)?),
            ("coordinate", at) if step.contains_key("start_coordinate") => format!(" to {}", list(at)?),
            ("coordinate", at) => format!(" at {}", list(at)?),
            ("duration" | "seconds", time) => format!(" for {time} s"),
            // Nothing is left out only because nobody thought of it here.
            (key, value) => format!(", {} {value}", key.replace('_', " ")),
        };
    }
    Some(words)
}

fn deeds(value: &Value, tells_text: bool) -> Option<Vec<String>> {
    value.as_array().filter(|all| !all.is_empty())?.iter().map(|step| deed(step, tells_text)).collect()
}

/// The most important part of the input of a tool, in one line.
pub fn brief(input: &Value) -> String {
    if let Some(main) = MAIN.iter().find_map(|key| input[*key].as_str()).filter(|text| !text.trim().is_empty()) {
        return line(main);
    }
    let of = |(key, value): (&String, &Value)| match value {
        _ if ["space", "vm", "machine"].contains(&key.as_str()) => None,
        Value::Null | Value::Bool(false) => None,
        Value::Bool(true) => Some(key.replace('_', " ")),
        Value::String(text) if QUIET.contains(&key.as_str()) => {
            Some(format!("{key} of {} characters", text.chars().count()))
        }
        Value::String(text) => Some(format!("{key} {text}")),
        value => Some(deeds(value, false).map_or_else(|| format!("{key} {value}"), |deeds| deeds.join(", "))),
    };
    line(&input.as_object().into_iter().flatten().filter_map(of).collect::<Vec<_>>().join(", ").replace('\n', " "))
}

/// The same without passwords, which are nothing for a screen or a list of what happened.
fn open(key: &str, value: &Value) -> Value {
    match value {
        Value::String(text) if ["password", "product_key"].contains(&key) && !text.is_empty() => "(not shown)".into(),
        Value::Object(all) => all.iter().map(|(key, value)| (key.clone(), open(key, value))).collect(),
        value => value.clone(),
    }
}

/// All of the input of a tool, for people.
pub fn detail(input: &Value) -> String {
    const MOST: usize = 20_000;
    let Some(all) = input.as_object() else { return String::new() };
    let mut lines = Vec::new();
    let main = all.iter().find(|(key, _)| *key == "command");
    for (key, value) in main.into_iter().chain(all.iter().filter(|(key, _)| *key != "command")) {
        let value = &open(key, value);
        let key = key.replace('_', " ");
        match value {
            Value::Null | Value::Bool(false) => {}
            Value::Bool(true) => lines.push(key),
            Value::String(text) if key == "command" => lines.push(text.clone()),
            Value::String(text) => lines.push(format!("{key}: {text}")),
            value => match deeds(value, true) {
                Some(deeds) => lines.extend(deeds.iter().enumerate().map(|(n, deed)| format!("{}. {deed}", n + 1))),
                None => lines.push(format!("{key}: {value}")),
            },
        }
    }
    // What a screen would not show is made visible, because it may be there to hide something.
    let show = |c: char| if c == '\n' || !c.is_control() { c.to_string() } else { c.escape_default().to_string() };
    emupilot_mcp::shortened(&lines.join("\n").chars().map(show).collect::<String>(), MOST)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn agent(name: &str) -> Who {
        Who { name: name.into(), outside: true, by_hand: false }
    }

    fn wish(command: &str) -> Wish {
        Wish {
            kind: "run_in_space debian".into(),
            label: "Run a command in a space (debian)".into(),
            detail: command.into(),
            stakes: Stakes::Acts,
        }
    }

    /// Lets an agent run a command, and says what comes of asking for that.
    fn run(watch: &Watch, id: u64, who: &Who, wish: &Wish) -> Option<Result<(), &'static str>> {
        let input = json!({ "space": "debian", "command": wish.detail });
        watch.begins(id, who.clone(), "Run a command in a space", &input, Arc::default());
        watch.decide(id, wish)
    }

    #[test]
    fn passwords_are_not_shown() {
        let shown = detail(&json!({ "password": "sesame", "user": { "name": "me", "password": "sesame" } }));
        assert_eq!(shown, "password: (not shown)\nuser: {\"name\":\"me\",\"password\":\"(not shown)\"}");
    }

    #[test]
    fn what_agents_do_on_a_screen_is_told_in_words() {
        let input = json!({ "space": "debian", "actions": [
            { "action": "left_click", "coordinate": [190, 1040] },
            { "action": "left_click_drag", "start_coordinate": [1, 2], "coordinate": [3, 4] },
            { "action": "scroll", "scroll_direction": "down", "scroll_amount": 5 },
            { "action": "wait", "duration": 1.5 },
            { "action": "type", "text": "sesame\n2. Wait" },
        ] });
        // What is typed cannot look like something else that is done.
        let all = "space: debian\n1. Left click at 190, 1040\n2. Left click drag from 1, 2 to 3, 4\n\
                   3. Scroll down, scroll amount 5\n4. Wait for 1.5 s\n5. Type \"sesame\\n2. Wait\"";
        let mut lines: Vec<_> = detail(&input).lines().map(str::to_owned).collect();
        lines.sort_by_key(|line| !line.starts_with("space"));
        assert_eq!(lines.join("\n"), all);
        let short = "Left click at 190, 1040, Left click drag from 1, 2 to 3, 4, Scroll down, scroll amount 5, \
                     Wait for 1.5 s, Type 14 characters";
        assert_eq!(brief(&input), short);
        let other = json!({ "actions": [{ "action": "left_click" }, 7] });
        assert_eq!(detail(&other), "actions: [{\"action\":\"left_click\"},7]", "nothing is lost");
    }

    #[test]
    fn somebody_is_asked_before_something_changes() {
        let (watch, claude) = (Watch::new(Care::Ask, None), agent("Claude Code"));
        let look = Wish { stakes: Stakes::Looks, ..wish("ls") };
        assert_eq!(run(&watch, 1, &claude, &look), Some(Ok(())));
        assert!(watch.question().is_none());

        assert_eq!(run(&watch, 2, &claude, &wish("rm -r x")), None);
        assert_eq!(watch.decide(2, &wish("rm -r x")), None, "asking again asks nobody twice");
        let question = watch.question().unwrap();
        assert_eq!((question.wish.detail.as_str(), &question.steps[..]), ("rm -r x", &[2][..]));
        assert_eq!(watch.steps()[0].outcome, Outcome::Waiting);
        assert!(watch.work().unwrap().asks);
        assert!(watch.answer(question.id, Answer::Once));
        assert_eq!(watch.decide(2, &wish("rm -r x")), Some(Ok(())));
        watch.ended(2, None);
        assert_eq!(watch.steps()[0].outcome, Outcome::Done);
        assert!(!watch.answer(question.id, Answer::No), "it was answered");

        // Once is once, and all of a kind is for one agent.
        assert_eq!(run(&watch, 3, &claude, &wish("rm -r y")), None);
        watch.answer(watch.question().unwrap().id, Answer::Kind);
        assert_eq!(watch.decide(3, &wish("rm -r y")), Some(Ok(())));
        assert_eq!(run(&watch, 4, &claude, &wish("rm -r z")), Some(Ok(())));
        assert_eq!(run(&watch, 5, &agent("Other"), &wish("rm -r z")), None);
        assert_eq!(
            run(&watch, 6, &Who { outside: false, ..claude.clone() }, &wish("rm")),
            None,
            "it only has the name"
        );
        let elsewhere = Wish { kind: "run_in_space root".into(), ..wish("id") };
        assert_eq!(run(&watch, 7, &claude, &elsewhere), None);
        watch.answer(watch.questions().last().unwrap().id, Answer::All);
        assert_eq!(watch.decide(7, &elsewhere), Some(Ok(())));
        assert_eq!(run(&watch, 8, &claude, &Wish { kind: "phone_tap".into(), ..wish("x 1") }), Some(Ok(())));
        assert_eq!(watch.grants().len(), 1, "everything includes what was allowed before");
        watch.forget(&watch.grants()[0]);
        assert_eq!(run(&watch, 9, &claude, &wish("rm -r z")), None);
    }

    #[test]
    fn a_no_holds_for_a_while_and_a_late_yes_is_not_lost() {
        let (watch, claude) = (Watch::new(Care::Ask, None), agent("Claude Code"));
        assert_eq!(run(&watch, 1, &claude, &wish("a")), None);
        watch.answer(watch.question().unwrap().id, Answer::No);
        assert_eq!(watch.decide(1, &wish("a")), Some(Err(REFUSED)));
        watch.ended(1, Some(REFUSED));
        assert_eq!(watch.steps()[0].outcome, Outcome::Refused);
        assert_eq!(run(&watch, 2, &claude, &wish("b")), Some(Err(REFUSED)));

        // An agent that cannot wait any longer comes again, and the answer waits for it.
        let watch = Watch::new(Care::Ask, None);
        assert_eq!(run(&watch, 1, &claude, &wish("a")), None);
        watch.leaves(1, true);
        watch.ended(1, Some(UNANSWERED));
        let question = watch.question().unwrap();
        assert!(question.steps.is_empty());
        watch.answer(question.id, Answer::Once);
        assert_eq!(run(&watch, 2, &claude, &wish("b")), None, "that is something else");
        assert_eq!(run(&watch, 3, &claude, &wish("a")), Some(Ok(())));
        assert_eq!(run(&watch, 4, &claude, &wish("a")), None, "once is once");
        // One that hangs up takes its question with it.
        watch.leaves(2, false);
        assert_eq!(watch.questions().iter().map(|q| q.steps[0]).collect::<Vec<_>>(), [4]);
    }

    #[test]
    fn whoever_holds_the_device_can_take_over() {
        let (watch, claude) = (Watch::new(Care::Free, None), agent("Claude Code"));
        assert_eq!(run(&watch, 1, &claude, &wish("a")), Some(Ok(())));
        watch.take(true);
        for who in [claude.clone(), Who { by_hand: true, ..agent("on phone") }] {
            assert_eq!(run(&watch, 2, &who, &wish("a")), Some(Err(TAKEN)));
            let private = Wish { stakes: Stakes::Private, ..wish("where") };
            assert_eq!(run(&watch, 3, &who, &private), Some(Err(TAKEN)), "what is on the screen is theirs");
            assert_eq!(run(&watch, 4, &who, &Wish { stakes: Stakes::Looks, ..wish("ls") }), Some(Ok(())));
        }
        watch.take(false);
        assert_eq!(run(&watch, 5, &claude, &wish("a")), Some(Ok(())));

        // Somebody who takes over does not have to answer first.
        let watch = Watch::new(Care::Ask, None);
        assert_eq!(run(&watch, 1, &claude, &wish("a")), None);
        watch.take(true);
        assert!(watch.question().is_none());
        assert_eq!(watch.decide(1, &wish("a")), Some(Err(TAKEN)));
        watch.stop(1);
        assert!(watch.steps()[0].stop.load(Ordering::SeqCst));
    }

    #[test]
    fn settings_decide_before_anybody_does() {
        let (watch, claude) = (Watch::new(Care::Look, None), agent("Claude Code"));
        let private = Wish { stakes: Stakes::Private, kind: "phone_location".into(), ..wish("") };
        assert_eq!(run(&watch, 1, &claude, &wish("a")), Some(Err(ONLY_LOOK)));
        assert_eq!(run(&watch, 2, &claude, &private), None);
        let hand = Who { by_hand: true, ..agent("on phone") };
        assert_eq!(run(&watch, 3, &hand, &wish("a")), Some(Ok(())), "somebody typed that");
        watch.set_care(Care::Free);
        assert_eq!(watch.decide(2, &private), Some(Ok(())));
        assert!(watch.question().is_none());

        // What nobody can bring back is asked about every time.
        watch.set_care(Care::Ask);
        let last = Wish { stakes: Stakes::Final, kind: "delete_space".into(), ..wish("debian") };
        assert_eq!(run(&watch, 4, &claude, &last), None);
        watch.answer(watch.question().unwrap().id, Answer::Kind);
        assert_eq!(watch.decide(4, &last), Some(Ok(())));
        assert_eq!(run(&watch, 5, &claude, &last), None);
    }

    #[test]
    fn steps_are_told_in_words_and_written_down() {
        let input = json!({ "space": "debian", "command": "cd x\nmake", "background": true, "user": null });
        assert_eq!((place(&input), brief(&input)), ("debian".into(), "cd x…".into()));
        assert_eq!(detail(&input), "cd x\nmake\nspace: debian\nbackground");
        assert_eq!(brief(&json!({ "x": 5, "y": 7, "see": false })), "x 5, y 7");
        assert_eq!(brief(&json!({ "text": "hunter2\n" })), "text of 8 characters");
        assert_eq!(detail(&json!({ "text": "a\u{1b}[2K\rb" })), "text: a\\u{1b}[2K\\rb");

        let path = std::env::temp_dir().join(format!("emupilot-watch-{}.log", uuid::Uuid::new_v4()));
        let watch = Watch::new(Care::Free, Some(path.clone()));
        run(&watch, 1, &agent("Claude\nCode"), &wish("make\nmake install"));
        watch.says(1, "arch", "Running make");
        watch.ended(1, Some("It broke.\nReally."));
        let text = watch.record();
        fs::remove_file(path).unwrap();
        assert!(
            text.contains("  Run a command in a space (arch): Running make  [failed: It broke.… after 0.0 s]\n"),
            "{text}"
        );
        assert_eq!(text.lines().count(), 1);
        for id in 0..400 {
            watch.begins(id, agent("a"), "b", &json!({}), Arc::default());
        }
        assert_eq!(watch.steps().len(), MOST_STEPS);
        let _ = fs::remove_file(watch.log.as_ref().unwrap());
    }

    #[test]
    fn whoever_waits_hears_of_a_change() {
        let watch = Watch::new(Care::Ask, None);
        let seen = watch.changes();
        assert_eq!(watch.wait(seen, Duration::from_millis(10)), seen);
        let other = watch.clone();
        let later = std::thread::spawn(move || other.wait(seen, Duration::from_secs(20)));
        run(&watch, 1, &agent("a"), &wish("b"));
        assert!(later.join().unwrap() > seen);
    }
}
