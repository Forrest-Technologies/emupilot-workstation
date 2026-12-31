//! What agents do in spaces: make them, run programs in them, and read and write their files.

use super::{House, Shown, lock};
use crate::{
    console::Guest,
    model::FLAVOURS,
    shell::{Job, Shell},
};
use anyhow::{Context, Result, bail, ensure};
use emupilot_core::base64;
use emupilot_mcp::{
    Call, Effect, Reply, Stakes, Tool,
    image::{Picture, fit},
    shortened, size, tool,
};
use emupilot_space::{
    images::{Progress, Source},
    power::Power,
    pty::Start,
    space::{ANDROID, POWERS, Space},
};
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::json;
use std::{
    cell::Cell,
    sync::Arc,
    thread::sleep,
    time::{Duration, Instant},
};

/// How much of what a program wrote agents get to see at once.
const MOST_SHOWN: usize = 30_000;
/// How much of it is kept until they ask.
const MOST_KEPT: usize = 1 << 20;
const LARGEST_FILE: usize = 32 << 20;
const LONGEST_WAIT: u64 = 600;

pub(super) fn forty_five() -> u64 {
    45
}

/// Another way to say what happens to all tools here: they know the house they are in.
pub(super) fn made<I: serde::de::DeserializeOwned + JsonSchema + 'static>(
    house: &Arc<House>,
    (name, title, description): (&'static str, &'static str, &'static str),
    effect: Effect,
    work: fn(&House, &Call, I) -> Result<Reply>,
) -> Tool {
    let house = house.clone();
    tool(name, title, description, effect, move |call, input| work(&house, call, input))
}

pub fn tools(house: &Arc<House>) -> Vec<Tool> {
    vec![
        made(
            house,
            (
                "list_spaces",
                "List the spaces",
                "Lists the Linux systems on this device, and with which rights the device itself can be used. Begin \
                 with this.",
            ),
            Effect::Looks,
            list,
        ),
        made(
            house,
            (
                "run_in_space",
                "Run a command in a space",
                "Runs a command line or a script with sh in a space, or on the device itself, and answers with what it \
                 wrote and its exit code. What takes longer than `wait_seconds` goes on in the background, and \
                 space_job follows it. Servers that a command starts go on as well.",
            ),
            Effect::Destroys,
            run,
        ),
        made(
            house,
            (
                "space_job",
                "Follow a running command",
                "Reads what a command from run_in_space has written since the last time, waits for it, types into it or \
                 ends it. Without `job` it lists all of them, and also the terminals the user has open in the app, \
                 which can be read and used in the same way.",
            ),
            Effect::Changes,
            follow,
        )
        .weighed(|input| {
            let acts = !input["input"].is_null() || input["stop"] == true || input["end_input"] == true;
            if acts { Stakes::Acts } else { Stakes::Looks }
        }),
        made(
            house,
            (
                "read_space_file",
                "Read a file in a space",
                "Reads a file in a space, or on the device itself. Text comes as text and pictures as pictures.",
            ),
            Effect::Looks,
            read,
        ),
        made(
            house,
            (
                "write_space_file",
                "Write a file in a space",
                "Writes a file in a space, or on the device itself, and the folders above it where they are missing. \
                 With `replace` it changes one place in a text file and leaves the rest as it is.",
            ),
            Effect::Destroys,
            write,
        ),
        made(
            house,
            (
                "create_space",
                "Make a space",
                "Makes a new space from a container image for ARM64 or from a root file system. That takes seconds for \
                 Alpine, and a minute or two for larger ones. Its packages come from the package manager of that \
                 Linux, as anywhere else.",
            ),
            Effect::Changes,
            create,
        ),
        made(
            house,
            (
                "delete_space",
                "Delete a space",
                "Ends all programs of a space and deletes it with all of its files. Nothing brings them back. \
                 /shared and /sdcard are not part of it.",
            ),
            Effect::Destroys,
            delete,
        )
        .weighed(|_| Stakes::Final),
    ]
}

impl House {
    /// Makes sure that there is something by that name before a program is started for it.
    fn knows(&self, space: &str) -> Result<()> {
        if space != ANDROID && !POWERS.contains(&space) {
            self.shelf.get(space)?;
        }
        Ok(())
    }

    pub(super) fn start<'a>(&'a self, space: &'a str, user: Option<&'a str>, words: &'a [String]) -> Start<'a> {
        // Nobody can be somebody else on the device itself.
        let user = user.filter(|_| self.shelf.get(space).is_ok());
        Start { helper: &self.helper, shelf: &self.shelf.dir, space, user, folder: None, words }
    }

    /// Runs one of the scripts here to its end, and gives what it wrote.
    fn script(&self, call: &Call, at: &Place, script: &str, more: &[&str], input: Vec<u8>) -> Result<Vec<u8>> {
        self.knows(&at.space)?;
        let mut words: Vec<String> = ["sh", "-c", script, "sh", &at.path].map(str::to_owned).to_vec();
        words.extend(more.iter().map(|word| word.to_string()));
        let start = self.start(&at.space, at.user.as_deref(), &words);
        let job = lock(self.shells).work(
            start,
            &format!("{} ...", script.lines().next().unwrap_or_default()),
            LARGEST_FILE * 2,
        )?;
        job.forget();
        job.write(input, true)?;
        let code = wait(call, Duration::from_secs(LONGEST_WAIT), || job.result().filter(|_| job.waiting().1));
        if !matches!(code, Ok(Some(_))) {
            job.stop();
        }
        let code = code?.context("This took too long.")?;
        let output = job.take().0;
        if code != 0 {
            let why = String::from_utf8_lossy(&output);
            bail!("{}", if why.trim().is_empty() { "This did not work." } else { why.trim() });
        }
        Ok(output)
    }
}

/// Waits like [`Call::until`], but notices at once what is over quickly.
pub(super) fn wait<T>(call: &Call, limit: Duration, mut done: impl FnMut() -> Option<T>) -> Result<Option<T>> {
    let start = Instant::now();
    while start.elapsed() < limit.min(Duration::from_secs(1)) {
        call.is_wanted()?;
        if let Some(found) = done() {
            return Ok(Some(found));
        }
        sleep(Duration::from_millis(5));
    }
    call.until(limit.saturating_sub(start.elapsed()), || Ok(done()))
}

pub(super) fn seconds(wanted: u64) -> Duration {
    Duration::from_secs(wanted.min(LONGEST_WAIT))
}

// ---- Which there are -------------------------------------------------------------------------------------

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Nothing {}

fn list(house: &House, _: &Call, _: Nothing) -> Result<Reply> {
    let busy = lock(house.shells).names();
    let describe = |space: &Space| {
        let user = if space.user.is_empty() { "root" } else { &space.user };
        json!({ "name": space.name, "source": space.source, "user": user, "running": busy.contains(&space.name) })
    };
    let spaces: Vec<_> = house.shelf.list().iter().map(describe).collect();
    let service = Power::known(&house.shelf).and_then(|power| power.connect().ok()).map(|(service, _)| service);
    let [adb, root] = POWERS;
    let device = [
        json!({ "name": ANDROID, "rights": "those of the app", "available": true }),
        json!({ "name": adb, "rights": "those of adb", "available": service.is_some() }),
        json!({ "name": root, "rights": "all", "available": service.is_some_and(|service| service.is_root()) }),
    ];
    Reply::json(&json!({ "spaces": spaces, "device": device, "shared_folder": house.shelf.shared() }))
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Create {
    /// One of debian, ubuntu, alpine, arch, fedora, kali, tumbleweed, void, termux and python, or any container image
    /// such as node:22 or ghcr.io/owner/name:tag, or a https link to a .tar.gz, .tar.xz or .tar.zst.
    source: String,
    /// What to call it: small letters, digits, dots and dashes. After its source when left out.
    name: Option<String>,
}

fn create(house: &House, call: &Call, input: Create) -> Result<Reply> {
    let known = FLAVOURS.iter().find(|flavour| flavour.name == input.source.trim());
    let source = known.map_or(input.source.trim(), |flavour| flavour.source);
    let wanted = match (&input.name, known) {
        (Some(name), _) => name.clone(),
        (None, Some(flavour)) => house.shelf.free_name(flavour.name),
        (None, None) => house.shelf.free_name(&Source::parse(source)?.name()),
    };
    let told = Cell::new(None::<Instant>);
    let listener = |Progress { what, done, total }: Progress| {
        if told.get().is_none_or(|at| at.elapsed() > Duration::from_secs(1)) {
            told.set(Some(Instant::now()));
            let of = if total > 0 { format!(" of {}", size(total)) } else { String::new() };
            call.tell(&format!("{what}: {}{of}", size(done)));
        }
        call.is_wanted().is_ok()
    };
    let space = house.shelf.create(&wanted, source, &listener)?;
    (house.show)(Shown::Made(space.name.clone()));
    Ok(Reply::text(format!("The space {} is ready, made from {}.", space.name, space.source)))
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Delete {
    /// Name of the space.
    space: String,
}

fn delete(house: &House, _: &Call, input: Delete) -> Result<Reply> {
    house.shelf.get(&input.space)?;
    lock(house.shells).stop(Some(&input.space));
    house.shelf.delete(&input.space)?;
    (house.show)(Shown::Gone(input.space.clone()));
    Ok(Reply::text(format!("The space {} is gone.", input.space)))
}

// ---- Programs --------------------------------------------------------------------------------------------

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Run {
    /// Name of the space, or android, adb or root for the device itself.
    space: String,
    /// The command line or script.
    command: String,
    /// Folder to work in. The home folder when left out.
    folder: Option<String>,
    /// Who runs it, by name or number. The user of the space when left out, which is root in most of them.
    user: Option<String>,
    /// Text for its standard input.
    input: Option<String>,
    /// How long to wait for the end, at most 600.
    #[serde(default = "forty_five")]
    wait_seconds: u64,
    /// Answers at once, and leaves the standard input open for space_job.
    #[serde(default)]
    background: bool,
    /// Runs it in a terminal, for programs that ask questions or draw on the whole screen. It is a window in the app, so
    /// the user can watch and help. The answer is what the terminal shows.
    #[serde(default)]
    terminal: bool,
}

fn run(house: &House, call: &Call, input: Run) -> Result<Reply> {
    house.knows(&input.space)?;
    let words = ["sh", "-c", &input.command].map(str::to_owned);
    let start = Start { folder: input.folder.as_deref(), ..house.start(&input.space, input.user.as_deref(), &words) };
    let limit = if input.background { Duration::from_secs(1) } else { seconds(input.wait_seconds) };
    if input.terminal {
        let shell = lock(house.shells).open(start)?;
        if !(house.show)(Shown::Window(input.space.clone(), shell.clone())) {
            shell.stop();
            bail!("The app is not open on the device, so it cannot show a terminal. Run this without `terminal`.");
        }
        if let Some(text) = input.input {
            shell.terminal().send(typed(&text));
        }
        settle(call, &shell, limit)?;
        return Ok(screen(&shell, USUAL_LINES));
    }
    let job = lock(house.shells).work(start, &input.command, MOST_KEPT)?;
    match input.input {
        Some(text) => job.write(text.into_bytes(), !input.background)?,
        None if !input.background => job.write(Vec::new(), true)?,
        None => {}
    }
    if let Err(gone) = wait(call, limit, || job.result()) {
        // Nobody would ever ask for it again.
        job.stop();
        job.forget();
        return Err(gone);
    }
    Ok(report(&job))
}

/// What a program wrote since the last time, and how it is.
fn report(job: &Job) -> Reply {
    let result = job.result();
    if result.is_some() {
        // Its last words may still be on their way. Something that it leaves behind may never be done with writing.
        let start = Instant::now();
        let mut before = job.waiting();
        while !before.1 && start.elapsed() < Duration::from_millis(500) {
            sleep(Duration::from_millis(20));
            let now = job.waiting();
            if now == before {
                break;
            }
            before = now;
        }
    }
    let (text, lost) = job.take();
    let mut answer = if lost > 0 { format!("[{} before this were not kept]\n", size(lost)) } else { String::new() };
    let text = String::from_utf8_lossy(&text).replace("\r\n", "\n");
    if !text.trim().is_empty() {
        answer += shortened(text.trim_end(), MOST_SHOWN).trim_start_matches('\n');
        answer.push('\n');
    }
    let took = job.since.elapsed().as_secs_f32();
    let id = job.id;
    match result {
        Some(code) => {
            job.forget();
            answer += &format!("[exit code {code} after {took:.1} seconds]");
            if job.runs() {
                answer += &format!("\n[something that it started still runs, as job {id}]");
            }
        }
        None => answer += &format!("[still running after {took:.1} seconds, as job {id}. Follow it with space_job]"),
    }
    Reply::text(answer)
}

/// How many lines of a terminal are shown when nobody says otherwise.
const USUAL_LINES: usize = 60;

fn usual_lines() -> usize {
    USUAL_LINES
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Follow {
    /// Its number, from run_in_space. Lists all when left out.
    job: Option<u32>,
    /// Text to type into it, or for its standard input. A line needs a line break at its end. In terminals, control
    /// characters are keys, such as \u0003 for Ctrl+C and \u001b[A for the arrow up.
    input: Option<String>,
    /// Nothing more will follow on its standard input.
    #[serde(default)]
    end_input: bool,
    /// Ends it, with everything that it started.
    #[serde(default)]
    stop: bool,
    /// How long to wait for its end, or for `until`, at most 600.
    #[serde(default)]
    wait_seconds: u64,
    /// Text to wait for in what it writes.
    until: Option<String>,
    /// For terminals: how many of the last lines to show.
    #[serde(default = "usual_lines")]
    lines: usize,
}

fn follow(house: &House, call: &Call, input: Follow) -> Result<Reply> {
    let (jobs, windows) = {
        let shells = lock(house.shells);
        (shells.jobs(), shells.windows().to_vec())
    };
    let Some(id) = input.job else {
        let state = |result: Option<i32>, runs: bool| match (result, runs) {
            (None, _) => "running".to_owned(),
            (Some(code), true) => format!("exit code {code}, with something that still runs"),
            (Some(code), false) => format!("exit code {code}"),
        };
        let jobs = jobs.iter().map(|job| {
            let state = state(job.result(), job.runs());
            let seconds = job.since.elapsed().as_secs();
            json!({ "job": job.id, "space": job.space, "command": shortened(&job.command, 200), "state": state, "seconds": seconds })
        });
        let windows = windows.iter().map(|shell| {
            let (title, state) = (shell.terminal().title(), state(shell.result(), true));
            let command = shortened(shell.command.trim_start_matches("sh -c "), 200);
            json!({ "job": shell.id, "space": shell.space, "command": command, "terminal": title, "state": state })
        });
        return Reply::json(&jobs.chain(windows).collect::<Vec<_>>());
    };
    let limit = seconds(input.wait_seconds);
    if let Some(shell) = windows.iter().find(|shell| shell.id == id) {
        ensure!(!input.end_input, "A terminal is not closed like this. Ctrl+D is \\u0004 in `input`.");
        if let Some(text) = &input.input {
            shell.terminal().send(typed(text));
        }
        if input.stop {
            shell.stop();
        } else if let Some(text) = &input.until {
            wait(call, limit, || (shell.terminal().text().contains(text) || shell.result().is_some()).then_some(()))?;
        } else if input.input.is_some() || limit > Duration::ZERO {
            settle(call, shell, limit)?;
        }
        return Ok(screen(shell, input.lines));
    }
    let job = jobs.iter().find(|job| job.id == id);
    let job = job.with_context(|| format!("There is no job {id} any more. space_job without a number lists them."))?;
    if input.stop {
        job.stop();
        job.forget();
        let (text, _) = job.take();
        let text = shortened(String::from_utf8_lossy(&text).trim_end(), MOST_SHOWN);
        return Ok(Reply::text(format!("{text}\n[stopped]").trim_start()));
    }
    if input.input.is_some() || input.end_input {
        job.write(input.input.unwrap_or_default().into_bytes(), input.end_input)?;
        // It is likely to say something about that.
        wait(call, Duration::from_millis(500), || (job.waiting().0 > 0).then_some(()))?;
    }
    wait(call, limit, || {
        let is_there = input.until.as_ref().is_some_and(|text| job.has_written(text));
        (is_there || job.result().is_some()).then_some(())
    })?;
    Ok(report(job))
}

/// What a person would press for that text.
fn typed(text: &str) -> Vec<u8> {
    text.replace("\r\n", "\n").replace('\n', "\r").into_bytes()
}

/// Waits until a terminal has nothing new to show, or until its program ends when there is more time.
fn settle(call: &Call, shell: &Shell, limit: Duration) -> Result<()> {
    let (start, mut before, mut since) = (Instant::now(), shell.terminal().changes(), Instant::now());
    wait(call, limit.max(Duration::from_secs(3)), || {
        let now = shell.terminal().changes();
        if now != before {
            (before, since) = (now, Instant::now());
        }
        let is_quiet = since.elapsed() > Duration::from_millis(300);
        // Programs take a moment before they show anything at all.
        let had_time = start.elapsed() > limit.min(Duration::from_secs(1)).max(Duration::from_millis(500));
        (is_quiet && (shell.result().is_some() || had_time)).then_some(())
    })?;
    Ok(())
}

fn screen(shell: &Shell, lines: usize) -> Reply {
    let text = shell.terminal().text();
    let all: Vec<&str> = text.lines().collect();
    let text = all[all.len().saturating_sub(lines.max(1))..].join("\n");
    let state = match shell.result() {
        Some(code) => format!("[exit code {code}]"),
        None => format!("[running in a terminal, as job {}]", shell.id),
    };
    Reply::text(format!("{}\n{state}", shortened(&text, MOST_SHOWN)).trim_start())
}

// ---- Files -----------------------------------------------------------------------------------------------

struct Place {
    space: String,
    path: String,
    user: Option<String>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Read {
    /// Name of the space, or android, adb or root for the device itself.
    space: String,
    /// Path of the file. One without a slash in front begins in the home folder.
    path: String,
    /// The first line to show, counted from 1.
    #[serde(default)]
    from_line: usize,
    /// How many lines to show.
    lines: Option<usize>,
    /// Who reads it, as in run_in_space.
    user: Option<String>,
}

fn read(house: &House, call: &Call, input: Read) -> Result<Reply> {
    let at = Place { space: input.space, path: input.path, user: input.user };
    let script = "[ ! -d \"$1\" ] || { echo \"$1 is a folder.\"; exit 1; }\nexec head -c \"$2\" -- \"$1\"";
    let bytes = house.script(call, &at, script, &[&(LARGEST_FILE + 1).to_string()], Vec::new())?;
    ensure!(
        bytes.len() <= LARGEST_FILE,
        "This file is larger than {}. Read a part of it with head, tail or grep.",
        size(LARGEST_FILE as u64)
    );
    if bytes.starts_with(b"\x89PNG") {
        let shot = Picture::from_png(&bytes)?;
        let picture = shot.picture;
        let text = format!("A picture of {} x {} pixels.", picture.width, picture.height);
        let (w, h) = fit(picture.width, picture.height);
        return Reply::text(text).and_image(call, "image/png", &picture.shrunk_to(w, h).png()?);
    }
    let kind = match &bytes[..] {
        [0xff, 0xd8, 0xff, ..] => Some("image/jpeg"),
        [b'G', b'I', b'F', b'8', ..] => Some("image/gif"),
        [b'R', b'I', b'F', b'F', _, _, _, _, b'W', b'E', b'B', b'P', ..] => Some("image/webp"),
        _ => None,
    };
    if let Some(kind) = kind.filter(|_| bytes.len() < 5 << 20) {
        return Reply::text(format!("A picture, {}.", size(bytes.len() as u64))).and_image(call, kind, &bytes);
    }
    let Ok(text) = std::str::from_utf8(&bytes) else {
        let start: Vec<String> = bytes.iter().take(32).map(|b| format!("{b:02x}")).collect();
        let length = size(bytes.len() as u64);
        return Ok(Reply::text(format!("This is no text. It has {length} and begins with {}.", start.join(" "))));
    };
    let all: Vec<&str> = text.lines().collect();
    let from = input.from_line.max(1);
    let (mut shown, mut length) = (Vec::new(), 0);
    for line in all.iter().skip(from - 1).take(input.lines.unwrap_or(usize::MAX)) {
        length += line.len() + 1;
        if length > 2 * MOST_SHOWN && !shown.is_empty() {
            break;
        }
        shown.push(*line);
    }
    let text = shortened(&shown.join("\n"), 2 * MOST_SHOWN);
    Ok(match (shown.len(), all.len()) {
        (count, total) if count == total => Reply::text(text),
        (0, total) => Reply::text(format!("[There are only {total} lines.]")),
        (count, total) => Reply::text(format!("{text}\n[lines {from} to {} of {total}]", from + count - 1)),
    })
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Write {
    /// Name of the space, or android, adb or root for the device itself.
    space: String,
    /// Path of the file. One without a slash in front begins in the home folder.
    path: String,
    /// What is in it afterwards, or takes the place of `replace`.
    #[serde(default)]
    text: String,
    /// A text that is in the file exactly once.
    replace: Option<String>,
    /// Content that is no text, as Base64, instead of `text`.
    base64: Option<String>,
    /// Adds it to the end of what is there.
    #[serde(default)]
    append: bool,
    /// Lets it run as a program.
    #[serde(default)]
    executable: bool,
    /// Who writes it, as in run_in_space.
    user: Option<String>,
}

fn write(house: &House, call: &Call, input: Write) -> Result<Reply> {
    let at = Place { space: input.space, path: input.path, user: input.user };
    let mut data = match input.base64 {
        Some(text) => base64::decode(&text).context("This is not Base64.")?,
        None => input.text.into_bytes(),
    };
    if let Some(old) = input.replace {
        ensure!(!old.is_empty() && !input.append, "`replace` needs a text, and does not go together with `append`.");
        let before = house.script(call, &at, "exec cat -- \"$1\"", &[], Vec::new())?;
        let before = String::from_utf8(before).ok().context("This file is no text.")?;
        let count = before.matches(&old).count();
        ensure!(count == 1, "The text to replace is there {count} times, and has to be there once.");
        let new = String::from_utf8(data).ok().context("The new part is no text.")?;
        data = before.replacen(&old, &new, 1).into_bytes();
    }
    let length = size(data.len() as u64);
    let script = "case \"$1\" in */*) mkdir -p -- \"${1%/*}/\" || exit;; esac\n\
                  if [ \"$2\" = append ]; then cat >>\"$1\"; else cat >\"$1\"; fi || exit\n\
                  if [ \"$3\" = runs ]; then chmod +x -- \"$1\"; fi";
    let how = [if input.append { "append" } else { "" }, if input.executable { "runs" } else { "" }];
    house.script(call, &at, script, &how, data)?;
    Ok(Reply::text(format!("{length} are in {}.", at.path)))
}
