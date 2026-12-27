//! Terminals, and programs of spaces that run in them.

use std::{
    ffi::OsStr,
    fs::{File, OpenOptions},
    io::{self, PipeReader, PipeWriter, Read, Write},
    os::{
        fd::{AsRawFd, FromRawFd, OwnedFd},
        unix::{fs::OpenOptionsExt, process::CommandExt},
    },
    path::Path,
    process::{Child, Command, Stdio},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};

use serde::{Deserialize, Serialize};

use crate::sys::{self, Errno};

/// How many characters a terminal shows.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Size {
    pub rows: u16,
    pub columns: u16,
}

fn io_error(error: Errno) -> io::Error {
    io::Error::from_raw_os_error(error)
}

/// Makes a terminal. Gives the side of whoever shows it, and the side of the programs in it.
pub fn open(size: Size) -> io::Result<(File, File)> {
    let file = |path: &str| OpenOptions::new().read(true).write(true).custom_flags(libc::O_NOCTTY).open(path);
    let screen = file("/dev/ptmx")?;
    let (locked, mut number) = (0i32, 0u32);
    let result = unsafe {
        sys::check(libc::ioctl(screen.as_raw_fd(), sys::TIOCSPTLCK as _, &locked))
            .and_then(|_| sys::check(libc::ioctl(screen.as_raw_fd(), sys::TIOCGPTN as _, &mut number)))
    };
    result.map_err(io_error)?;
    resize(&screen, size)?;
    let programs = file(&format!("/dev/pts/{number}"))?;
    Ok((screen, programs))
}

/// Programs in the terminal hear of this.
pub fn resize(terminal: &File, size: Size) -> io::Result<()> {
    let size = libc::winsize { ws_row: size.rows, ws_col: size.columns, ws_xpixel: 0, ws_ypixel: 0 };
    sys::check(unsafe { libc::ioctl(terminal.as_raw_fd(), libc::TIOCSWINSZ as _, &size) }).map(drop).map_err(io_error)
}

/// The size of the terminal behind an open file, if it is one.
pub fn size(file: &impl AsRawFd) -> Option<Size> {
    let mut size: libc::winsize = unsafe { std::mem::zeroed() };
    let result = unsafe { libc::ioctl(file.as_raw_fd(), libc::TIOCGWINSZ as _, &mut size) };
    (result == 0).then_some(Size { rows: size.ws_row, columns: size.ws_col })
}

/// Makes the terminal on the input of this process its own, so that keys such as Ctrl+C reach it and what it starts.
/// Does nothing that would be forbidden between `fork` and `execve`.
pub fn own() -> io::Result<()> {
    unsafe {
        sys::check(libc::setsid()).map_err(io_error)?;
        sys::check(libc::ioctl(0, libc::TIOCSCTTY as _, 0)).map(drop).map_err(io_error)
    }
}

/// Connects a program with a terminal, as its only one.
pub fn attach(command: &mut Command, terminal: File) -> io::Result<()> {
    command.stdin(terminal.try_clone()?).stdout(terminal.try_clone()?).stderr(terminal);
    unsafe { command.pre_exec(own) };
    Ok(())
}

/// Connects a program with pipes instead.
pub fn pipes(command: &mut Command) -> &mut Command {
    command.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped())
}

/// A command for a space, or for the device under one of its names.
#[derive(Clone, Copy, Debug)]
pub struct Start<'a> {
    /// The program of this crate.
    pub helper: &'a Path,
    pub shelf: &'a Path,
    pub space: &'a str,
    /// Somebody else than usual.
    pub user: Option<&'a str>,
    /// Somewhere else than at home.
    pub folder: Option<&'a str>,
    /// The program and its arguments. Empty for a shell.
    pub words: &'a [String],
}

impl Start<'_> {
    pub fn command<S: AsRef<OsStr>>(&self, options: impl IntoIterator<Item = S>) -> Command {
        let mut command = Command::new(self.helper);
        command.arg("--shelf").arg(self.shelf).arg("run").args(options);
        for (option, value) in [("--user", self.user), ("--folder", self.folder)] {
            command.args(value.into_iter().flat_map(|value| [option, value]));
        }
        command.arg(self.space).arg("--").args(self.words);
        command
    }
}

/// A program of a space, usually in a terminal. What it leaves running in the background goes on after it, until this
/// is dropped.
pub struct Session {
    helper: Child,
    screen: Option<File>,
    report: File,
    killed: Arc<AtomicBool>,
}

/// The result of programs that were ended from here. It is that of shells for programs that somebody killed.
pub const KILLED: i32 = 128 + libc::SIGKILL;

impl Session {
    pub fn start(start: Start, size: Size) -> io::Result<Self> {
        let (screen, terminal) = open(size)?;
        let files = [terminal.try_clone()?.into(), terminal.try_clone()?.into(), terminal.into()];
        Self::begin(start, &["--terminal"], files, Some(screen))
    }

    /// The same without a terminal, for a program that nobody watches. All that it says goes the same way.
    pub fn quiet(start: Start, input: PipeReader, output: PipeWriter) -> io::Result<Self> {
        Self::begin(start, &[], [input.into(), output.try_clone()?.into(), output.into()], None)
    }

    fn begin(start: Start, options: &[&str], files: [Stdio; 3], screen: Option<File>) -> io::Result<Self> {
        let mut pipe = [0; 2];
        sys::check(unsafe { libc::pipe2(pipe.as_mut_ptr(), libc::O_CLOEXEC) }).map_err(io_error)?;
        // They were made just now and belong to nobody else.
        let [report, reports] = pipe.map(|file| unsafe { OwnedFd::from_raw_fd(file) });
        let number = reports.as_raw_fd();
        let mut command = start.command(options.iter().copied().chain(["--linger", "--report", &number.to_string()]));
        let [input, output, errors] = files;
        command.stdin(input).stdout(output).stderr(errors);
        let keep = move || sys::check(unsafe { libc::fcntl(number, libc::F_SETFD, 0) }).map(drop).map_err(io_error);
        unsafe { command.pre_exec(keep) };
        let helper = command.spawn()?;
        Ok(Self { helper, screen, report: report.into(), killed: Arc::default() })
    }

    /// The terminal, to read what programs write and to write what somebody types. None where there is none.
    pub fn screen(&self) -> Option<File> {
        self.screen.as_ref().and_then(|screen| screen.try_clone().ok())
    }

    /// Something that waits for the end of the first program and gives its result.
    pub fn end(&self) -> io::Result<impl FnOnce() -> i32 + Send + use<>> {
        let (mut report, killed) = (self.report.try_clone()?, self.killed.clone());
        Ok(move || {
            let mut text = String::new();
            let _ = report.read_to_string(&mut text);
            // The helper ends without a word when it could not even start.
            text.parse().unwrap_or(if killed.load(Ordering::SeqCst) { KILLED } else { 125 })
        })
    }

    pub fn resize(&self, size: Size) -> io::Result<()> {
        self.screen.as_ref().map_or(Ok(()), |screen| resize(screen, size))
    }

    /// Takes the terminal away, as when a window is closed. Programs that care about it end.
    pub fn close(&mut self) {
        let Some(screen) = self.screen.take() else { return };
        // Others may still read from it, so that the kernel would not notice.
        for request in [sys::TIOCGSID, libc::TIOCGPGRP as u32] {
            let mut group = 0;
            let result = unsafe { libc::ioctl(screen.as_raw_fd(), request as _, &mut group) };
            if result == 0 && group > 1 {
                unsafe { libc::kill(-group, libc::SIGHUP) };
            }
        }
    }

    /// Ends all of it at once.
    pub fn kill(&mut self) {
        self.killed.store(true, Ordering::SeqCst);
        // The kernel ends everything that the helper follows together with it.
        let _ = self.helper.kill();
        let _ = self.helper.wait();
    }

    /// Whether anything of it is still running, in the background too.
    pub fn runs(&mut self) -> bool {
        matches!(self.helper.try_wait(), Ok(None))
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        self.kill();
    }
}

/// Lets every key reach the program behind a terminal, until it is dropped.
pub struct Raw {
    terminal: File,
    before: libc::termios,
}

impl Raw {
    pub fn new(terminal: &File) -> io::Result<Self> {
        let terminal = terminal.try_clone()?;
        let mut before: libc::termios = unsafe { std::mem::zeroed() };
        sys::check(unsafe { libc::tcgetattr(terminal.as_raw_fd(), &mut before) }).map_err(io_error)?;
        let mut raw = before;
        unsafe {
            libc::cfmakeraw(&mut raw);
            sys::check(libc::tcsetattr(terminal.as_raw_fd(), libc::TCSANOW, &raw)).map_err(io_error)?;
        }
        Ok(Self { terminal, before })
    }
}

impl Drop for Raw {
    fn drop(&mut self) {
        unsafe { libc::tcsetattr(self.terminal.as_raw_fd(), libc::TCSANOW, &self.before) };
    }
}

/// Hands over all there is, piece by piece as it comes, until one side is closed.
pub fn pour(mut from: impl Read, mut to: impl FnMut(&[u8]) -> io::Result<()>) -> io::Result<()> {
    let mut piece = [0; 16 * 1024];
    loop {
        match from.read(&mut piece) {
            Ok(0) => return Ok(()),
            Ok(n) => to(&piece[..n])?,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            // A terminal without programs has nothing more to say.
            Err(e) if e.raw_os_error() == Some(libc::EIO) => return Ok(()),
            Err(e) => return Err(e),
        }
    }
}

/// Writes all of it, and says whether anybody was there to take it.
pub fn feed(to: &mut (impl Write + ?Sized), data: &[u8]) -> bool {
    to.write_all(data).and_then(|()| to.flush()).is_ok()
}

/// Gives up input and output, for a process that only watches over others from now on.
pub fn let_go() {
    if let Ok(nothing) = OpenOptions::new().read(true).write(true).open("/dev/null") {
        for file in 0..3 {
            unsafe { libc::dup2(nothing.as_raw_fd(), file) };
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SMALL: Size = Size { rows: 7, columns: 40 };

    #[test]
    fn a_program_has_a_terminal_of_its_own() {
        let (mut screen, terminal) = open(SMALL).unwrap();
        let mut command = Command::new("sh");
        command.args(["-c", "stty size; read line; echo got $line; stty size; echo ready; exec sleep 60"]);
        attach(&mut command, terminal).unwrap();
        let mut child = command.spawn().unwrap();
        drop(command);
        let mut text = String::new();
        let mut until = |what: &str, mut screen: &File| {
            let mut piece = [0; 100];
            while !text.contains(what) {
                let n = screen.read(&mut piece).unwrap();
                text += &String::from_utf8_lossy(&piece[..n]);
            }
        };
        until("7 40", &screen);
        resize(&screen, Size { rows: 8, ..SMALL }).unwrap();
        assert_eq!(size(&screen), Some(Size { rows: 8, ..SMALL }));
        screen.write_all(b"this\n").unwrap();
        until("got this\r\n8 40", &screen);
        until("ready", &screen);
        // Ctrl+C reaches what runs in it.
        screen.write_all(b"\x03").unwrap();
        assert!(!child.wait().unwrap().success());
        pour(screen, |_| Ok(())).unwrap();
    }
}
