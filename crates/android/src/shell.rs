//! Programs of spaces: those with a window in the app, and those that agents run without one.

use crate::{
    console::Guest,
    desktop::{Desktop, Wanted},
    terminal::Terminal,
};
use anyhow::{Context, Result};
use emupilot_space::{
    desktop::Room,
    pty::{Session, Size, Start, pour},
};
use std::{
    io::{self, PipeWriter, Write},
    sync::{
        Arc, Mutex, MutexGuard,
        atomic::{AtomicBool, AtomicU32, Ordering},
    },
    time::Instant,
};

/// How large a terminal is before anybody knows how much room there is for it.
const USUAL: Size = Size { rows: 24, columns: 80 };
/// How many programs that ended are remembered until somebody hears of it.
const MOST_ENDED: usize = 32;

/// The number by which agents know a program.
fn number() -> u32 {
    static NEXT: AtomicU32 = AtomicU32::new(1);
    NEXT.fetch_add(1, Ordering::Relaxed)
}

/// Waits on a thread for the result of the first program of a session.
fn result_of(session: &Session) -> Result<Arc<Mutex<Option<i32>>>> {
    let (end, result) = (session.end()?, Arc::new(Mutex::new(None)));
    let told = result.clone();
    std::thread::Builder::new().name("result".into()).spawn(move || {
        let code = end();
        *lock(&told) = Some(code);
    })?;
    Ok(result)
}

/// A program in a terminal, usually a shell, with everything that it started.
pub struct Shell {
    pub id: u32,
    pub space: String,
    /// What was asked for, or nothing for what the space starts with.
    pub command: String,
    session: Mutex<Session>,
    terminal: Arc<Terminal>,
    result: Arc<Mutex<Option<i32>>>,
}

fn lock<T>(what: &Mutex<T>) -> MutexGuard<'_, T> {
    what.lock().unwrap_or_else(|e| e.into_inner())
}

impl Shell {
    pub fn start(start: Start) -> Result<Self> {
        let session = Session::start(start, USUAL).context("The program that opens spaces cannot be started")?;
        let screen = session.screen().context("The terminal is gone")?;
        let terminal = Terminal::connect(screen.try_clone()?, screen, (USUAL.rows, USUAL.columns), || {})?;
        let result = result_of(&session)?;
        let (space, command) = (start.space.to_owned(), start.words.join(" "));
        Ok(Self { id: number(), space, command, session: Mutex::new(session), terminal, result })
    }

    /// Whether anything of it is still running, in the background too.
    pub fn runs(&self) -> bool {
        lock(&self.session).runs()
    }

    /// Lets its programs know that nobody is there any more.
    pub fn hang_up(&self) {
        lock(&self.session).close();
    }

    pub fn stop(&self) {
        lock(&self.session).kill();
    }
}

impl Guest for Shell {
    fn terminal(&self) -> &Terminal {
        &self.terminal
    }

    fn fits(&self) -> bool {
        true
    }

    fn fit(&self, rows: u16, columns: u16) {
        // What is there already is broken anew before programs hear of the new size and draw over it.
        self.terminal.resize(rows, columns);
        let _ = lock(&self.session).resize(Size { rows, columns });
    }

    fn result(&self) -> Option<i32> {
        *lock(&self.result)
    }
}

/// What a program wrote that nobody has read yet.
#[derive(Default)]
struct Output {
    text: Vec<u8>,
    /// How much was there before it and is gone.
    lost: u64,
    is_over: bool,
}

/// A program without a window. What it writes is kept until somebody asks for it.
pub struct Job {
    pub id: u32,
    pub space: String,
    /// What was asked for, by which it is recognised.
    pub command: String,
    pub since: Instant,
    session: Mutex<Session>,
    input: Mutex<Option<PipeWriter>>,
    output: Arc<Mutex<Output>>,
    result: Arc<Mutex<Option<i32>>>,
    /// Somebody knows that it ended.
    heard: AtomicBool,
}

impl Job {
    /// Keeps up to `most` bytes of output, the last ones.
    pub fn start(start: Start, command: &str, most: usize) -> Result<Self> {
        let (theirs, input) = io::pipe()?;
        let (reader, writer) = io::pipe()?;
        let session =
            Session::quiet(start, theirs, writer).context("The program that opens spaces cannot be started")?;
        let output = Arc::new(Mutex::new(Output::default()));
        let kept = output.clone();
        std::thread::Builder::new().name("output".into()).spawn(move || {
            let _ = pour(reader, |piece| {
                let mut output = lock(&kept);
                output.text.extend_from_slice(piece);
                let over = output.text.len().saturating_sub(most);
                // Not for every piece, because all the rest moves.
                if over > most / 4 {
                    output.text.drain(..over);
                    output.lost += over as u64;
                }
                Ok(())
            });
            lock(&kept).is_over = true;
        })?;
        Ok(Self {
            id: number(),
            space: start.space.to_owned(),
            command: command.to_owned(),
            since: Instant::now(),
            result: result_of(&session)?,
            session: Mutex::new(session),
            input: Mutex::new(Some(input)),
            output,
            heard: AtomicBool::new(false),
        })
    }

    /// Passes something to its input, on a thread because the program may take its time. With `last` nothing follows.
    pub fn write(&self, data: Vec<u8>, last: bool) -> Result<()> {
        let mut input = lock(&self.input);
        let mut to = input.as_ref().context("Its input was closed already.")?.try_clone()?;
        if last {
            *input = None;
        }
        std::thread::Builder::new().name("input".into()).spawn(move || to.write_all(&data))?;
        Ok(())
    }

    /// The result of the first program, once it has ended.
    pub fn result(&self) -> Option<i32> {
        *lock(&self.result)
    }

    /// What it wrote since the last time, and how much before that was lost.
    pub fn take(&self) -> (Vec<u8>, u64) {
        let mut output = lock(&self.output);
        (std::mem::take(&mut output.text), std::mem::take(&mut output.lost))
    }

    /// Whether that is in what it wrote since the last time.
    pub fn has_written(&self, text: &str) -> bool {
        let output = lock(&self.output);
        text.is_empty() || output.text.windows(text.len()).any(|part| part == text.as_bytes())
    }

    /// How much there is to take, and whether nothing will follow.
    pub fn waiting(&self) -> (usize, bool) {
        let output = lock(&self.output);
        (output.text.len(), output.is_over)
    }

    /// It does not have to be remembered any more once it has ended.
    pub fn forget(&self) {
        self.heard.store(true, Ordering::Relaxed);
    }

    /// Whether anything of it is still running, in the background too.
    pub fn runs(&self) -> bool {
        lock(&self.session).runs()
    }

    pub fn stop(&self) {
        lock(&self.session).kill();
    }
}

/// All programs that the app started in spaces. They go on when nobody looks at them.
#[derive(Default)]
pub struct Shells {
    windows: Vec<Arc<Shell>>,
    jobs: Vec<Arc<Job>>,
    desktops: Vec<Arc<Desktop>>,
    /// How large a display is that suits the screen of the device, once that is known.
    pub room: Option<Room>,
}

impl Shells {
    pub fn open(&mut self, start: Start) -> Result<Arc<Shell>> {
        let shell = Arc::new(Shell::start(start)?);
        self.windows.push(shell.clone());
        Ok(shell)
    }

    pub fn work(&mut self, start: Start, command: &str, most: usize) -> Result<Arc<Job>> {
        let job = Arc::new(Job::start(start, command, most)?);
        self.jobs.push(job.clone());
        Ok(job)
    }

    /// Makes a display in a space, with a desktop or a single program on it.
    pub fn show(&mut self, wanted: Wanted) -> Result<Arc<Desktop>> {
        let used: Vec<u32> = self.desktops.iter().map(|desktop| desktop.number).collect();
        let desktop = Desktop::start(wanted, &used)?;
        self.desktops.push(desktop.clone());
        Ok(desktop)
    }

    pub fn windows(&self) -> &[Arc<Shell>] {
        &self.windows
    }

    pub fn desktops(&self) -> &[Arc<Desktop>] {
        &self.desktops
    }

    /// The desktop of a space, if it has one that runs.
    pub fn desktop_of(&self, space: &str) -> Option<Arc<Desktop>> {
        let is_it = |d: &&Arc<Desktop>| d.space == space && !d.is_alone && d.result().is_none();
        self.desktops.iter().find(is_it).cloned()
    }

    /// Those that run, and those that ended and that nobody has heard of yet.
    pub fn jobs(&self) -> Vec<Arc<Job>> {
        let matters = |job: &&Arc<Job>| job.runs() || !job.heard.load(Ordering::Relaxed);
        self.jobs.iter().filter(matters).cloned().collect()
    }

    /// The spaces that have programs.
    pub fn names(&self) -> Vec<String> {
        let windows = self.windows.iter().map(|shell| shell.space.clone());
        let jobs = self.jobs.iter().filter(|job| job.runs()).map(|job| job.space.clone());
        let desktops = self.desktops.iter().map(|desktop| desktop.space.clone());
        let mut names: Vec<String> = windows.chain(jobs).chain(desktops).collect();
        names.sort();
        names.dedup();
        names
    }

    /// Hangs up where the window was closed, and forgets what has ended. Gives the names that are left.
    pub fn tidy(&mut self) -> Vec<String> {
        self.windows.retain(|shell| {
            let mut session = lock(&shell.session);
            // Only this list still knows it.
            if Arc::strong_count(shell) == 1 {
                session.close();
            }
            session.runs()
        });
        self.desktops.retain(|desktop| !desktop.is_over());
        // Agents that went away never ask.
        let ended = self.jobs.iter().rev().filter(|job| !job.runs()).map(|job| job.id);
        let old: Vec<u32> = ended.skip(MOST_ENDED).collect();
        self.jobs.retain(|job| job.runs() || !(job.heard.load(Ordering::Relaxed) || old.contains(&job.id)));
        self.names()
    }

    /// Ends all programs of a space, or of all of them, those in the background too.
    pub fn stop(&mut self, space: Option<&str>) {
        let is_meant = |name: &str| space.is_none_or(|space| name == space);
        self.windows.iter().filter(|shell| is_meant(&shell.space)).for_each(|shell| shell.stop());
        self.jobs.iter().filter(|job| is_meant(&job.space)).for_each(|job| job.stop());
        self.desktops.iter().filter(|desktop| is_meant(&desktop.space)).for_each(|desktop| desktop.stop());
        self.tidy();
    }
}

#[cfg(all(test, target_arch = "aarch64"))]
mod tests {
    use super::*;
    use std::{path::PathBuf, time::Duration};

    /// The helper, if it was built together with this.
    fn helper() -> Option<PathBuf> {
        let own = std::env::current_exe().ok()?;
        own.ancestors().skip(1).map(|folder| folder.join("emupilot-space")).find(|helper| helper.is_file())
    }

    fn wait(what: &str, mut until: impl FnMut() -> bool) {
        for _ in 0..500 {
            if until() {
                return;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        panic!("It never happened: {what}");
    }

    #[test]
    fn windows_come_and_go_while_programs_run() {
        let Some(helper) = helper() else {
            return eprintln!("Without the helper there is nothing to test. cargo test --workspace builds it.");
        };
        let shelf = std::env::temp_dir().join(format!("emupilot-shells-{}", uuid::Uuid::new_v4()));
        let mut shells = Shells::default();
        let words = |text: &str| vec!["sh".to_owned(), "-c".to_owned(), text.to_owned()];
        let open = |shells: &mut Shells, text: &str| {
            let words = words(text);
            let (user, folder) = (None, None);
            shells
                .open(Start { helper: &helper, shelf: &shelf, space: "android", user, folder, words: &words })
                .unwrap()
        };
        let shell = open(&mut shells, "stty size; read line; stty size; echo got $line; exit 3");
        wait("first size", || shell.terminal.line(0) == "24 80");
        shell.fit(10, 40);
        shell.terminal.send(b"abc\r".to_vec());
        wait("the answer", || shell.terminal.text().contains("10 40\ngot abc"));
        wait("the end", || shell.result() == Some(3));
        drop(shell);
        wait("forgotten", || shells.tidy().is_empty());

        // One whose window is closed hears of it, and one that does not care goes on until it is stopped.
        let shell = open(&mut shells, "trap '' HUP; echo ready; sleep 60; sleep 60");
        wait("ready", || shell.terminal.text().contains("ready"));
        let other = open(&mut shells, "echo ready; sleep 60");
        wait("ready", || other.terminal.text().contains("ready"));
        drop((shell, other));
        wait("only one is left", || shells.tidy().len() == 1 && shells.windows.len() == 1);
        std::thread::sleep(Duration::from_millis(100));
        assert_eq!(shells.tidy(), ["android"]);
        let last = shells.windows[0].clone();
        shells.stop(Some("android"));
        assert!(shells.tidy().is_empty());
        wait("how it ended", || last.result() == Some(emupilot_space::pty::KILLED));
        let _ = std::fs::remove_dir_all(shelf);
    }

    #[test]
    fn programs_without_a_window_are_remembered_until_somebody_asks() {
        let Some(helper) = helper() else { return };
        let shelf = std::env::temp_dir().join(format!("emupilot-jobs-{}", uuid::Uuid::new_v4()));
        let mut shells = Shells::default();
        let work = |shells: &mut Shells, text: &str, most: usize| {
            let words = ["sh", "-c", text].map(str::to_owned);
            let (user, folder) = (None, None);
            let start = Start { helper: &helper, shelf: &shelf, space: "android", user, folder, words: &words };
            shells.work(start, text, most).unwrap()
        };
        let text = |job: &Job| String::from_utf8(job.take().0).unwrap();

        let job = work(&mut shells, "cat; echo wrong >&2; exit 4", 1000);
        job.write(b"one\n".to_vec(), false).unwrap();
        wait("the first line", || job.waiting() == (4, false));
        assert_eq!((text(&job).as_str(), job.result()), ("one\n", None));
        job.write(b"two\n".to_vec(), true).unwrap();
        assert!(job.write(Vec::new(), true).is_err());
        wait("the end", || job.result() == Some(4) && job.waiting().1);
        assert_eq!(text(&job), "two\nwrong\n");
        assert!(shells.tidy().is_empty() && shells.jobs.len() == 1);
        job.forget();
        shells.tidy();
        assert!(shells.jobs.is_empty());

        // What it leaves behind goes on, and counts as running. What is too much is lost at the front.
        let job = work(&mut shells, "sleep 60 & seq 1000", 100);
        wait("the end", || job.result() == Some(0));
        wait("all of it", || lock(&job.output).text.ends_with(b"1000\n"));
        let (rest, lost) = job.take();
        assert!((100..=125).contains(&rest.len()) && lost + rest.len() as u64 == 3893, "{} {lost}", rest.len());
        assert_eq!(shells.tidy(), ["android"]);
        shells.stop(None);
        job.forget();
        assert!(shells.tidy().is_empty() && shells.jobs.is_empty());
        let _ = std::fs::remove_dir_all(shelf);
    }
}
