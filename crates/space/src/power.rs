//! Commands with the rights of `adb`, for the app and for all spaces.
//!
//! Android gives few rights to apps, and most of them to what `adb` starts. So this service is started once by somebody
//! who has them: with `adb` on a computer or on the device itself, with Shizuku, or with root. From then on, until the
//! device restarts, the app and its spaces can run commands with these rights.
//!
//! Any app can talk to the service, as Android has no other way between the two. So both sides first prove that they know
//! a secret, which only the app and the command that starts the service contain. The proof is about this one connection,
//! from its beginning to its end, so nobody in between can use it for another one. Nobody can read along, except those
//! with more rights.

use std::{
    fs::{self, File},
    io::{self, Read, Write},
    mem::ManuallyDrop,
    net::{Ipv4Addr, Shutdown, SocketAddr, TcpListener, TcpStream},
    os::{
        fd::{AsRawFd, FromRawFd},
        unix::{
            fs::PermissionsExt,
            process::{CommandExt, ExitStatusExt},
        },
    },
    path::{Path, PathBuf},
    process::{Child, Command, ExitStatus},
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant},
};

use anyhow::{Context, Result, anyhow, bail};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::{
    pty::{self, Size, feed, pour},
    space::Shelf,
    sys,
};

const FILE: &str = ".power.json";
/// Changes whenever the two sides would not understand each other any more.
const VERSION: &[u8] = b"emupilot power 1";
const PATIENCE: Duration = Duration::from_secs(5);
const LONGEST: usize = 1 << 20;

/// What it takes to use the service.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Power {
    pub port: u16,
    secret: String,
    /// How somebody starts the service, as they should be told when it is not there.
    #[serde(default)]
    pub how: String,
}

/// What a service says about itself.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Service {
    /// The user whose rights it has, which is 2000 for `adb` and 0 for root.
    pub user: u32,
    /// Its own program. It is another one after an update of the app.
    pub program: PathBuf,
}

impl Service {
    pub fn is_root(&self) -> bool {
        self.user == 0
    }
}

/// What is wanted from the service.
#[derive(Debug, Default, Serialize, Deserialize)]
struct Wish {
    words: Vec<String>,
    folder: PathBuf,
    env: Vec<(String, String)>,
    /// A terminal of this size, instead of pipes.
    terminal: Option<Size>,
    /// All the rights that the service has. Without this, one of root only gives those of `adb`.
    all: bool,
}

/// What a command had to say, and how it ended.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Answer {
    pub code: i32,
    pub output: Vec<u8>,
    pub errors: Vec<u8>,
}

impl Answer {
    /// The output of a command that did what it should.
    pub fn text(self) -> Result<String> {
        let text = |bytes: &[u8]| String::from_utf8_lossy(bytes).trim_end().to_string();
        if self.code != 0 {
            let said = if self.errors.is_empty() { text(&self.output) } else { text(&self.errors) };
            bail!("The command failed with {}. {said}", self.code);
        }
        Ok(text(&self.output))
    }
}

/// What a message is about.
mod kind {
    pub const HELLO: u8 = b'H';
    pub const WISH: u8 = b'W';
    pub const INPUT: u8 = b'I';
    pub const SIZE: u8 = b'S';
    pub const QUIT: u8 = b'Q';
    pub const OUTPUT: u8 = b'O';
    pub const ERRORS: u8 = b'E';
    pub const FAILED: u8 = b'F';
    pub const CODE: u8 = b'C';
}

/// Sends a message in one piece, so that small ones do not wait for each other.
fn send(mut line: &TcpStream, kind: u8, data: &[u8]) -> io::Result<()> {
    let mut message = Vec::with_capacity(5 + data.len());
    message.push(kind);
    message.extend((data.len() as u32).to_le_bytes());
    message.extend(data);
    line.write_all(&message)
}

fn receive(mut line: impl Read) -> io::Result<(u8, Vec<u8>)> {
    let mut head = [0; 5];
    line.read_exact(&mut head)?;
    let length = u32::from_le_bytes([head[1], head[2], head[3], head[4]]) as usize;
    if length > LONGEST {
        return Err(io::ErrorKind::InvalidData.into());
    }
    let mut data = vec![0; length];
    line.read_exact(&mut data)?;
    Ok((head[0], data))
}

/// Reads until some moment, however slowly the other side talks. Without it, a few bytes now and then would do to keep
/// somebody busy for as long as one likes.
struct Brief<'a>(&'a TcpStream, Instant);

impl Read for Brief<'_> {
    fn read(&mut self, to: &mut [u8]) -> io::Result<usize> {
        let left = self.1.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err(io::ErrorKind::TimedOut.into());
        }
        self.0.set_read_timeout(Some(left))?;
        self.0.read(to)
    }
}

/// A connection that several threads write to.
struct Shared(Mutex<TcpStream>);

impl Shared {
    fn send(&self, kind: u8, data: &[u8]) -> io::Result<()> {
        send(&self.0.lock().unwrap_or_else(|e| e.into_inner()), kind, data)
    }
}

fn random<const N: usize>() -> io::Result<[u8; N]> {
    let mut bytes = [0; N];
    File::open("/dev/urandom")?.read_exact(&mut bytes)?;
    Ok(bytes)
}

/// HMAC-SHA256.
fn seal(key: &[u8], parts: &[&[u8]]) -> [u8; 32] {
    let mut block = [0u8; 64];
    if key.len() > block.len() {
        block[..32].copy_from_slice(&Sha256::digest(key));
    } else {
        block[..key.len()].copy_from_slice(key);
    }
    let mut inner = Sha256::new_with_prefix(block.map(|b| b ^ 0x36));
    parts.iter().for_each(|part| inner.update(part));
    Sha256::new_with_prefix(block.map(|b| b ^ 0x5c)).chain_update(inner.finalize()).finalize().into()
}

/// Whether two secrets are the same. It takes equally long wherever they differ.
fn same(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0, |all, (a, b)| all | (a ^ b)) == 0
}

impl Power {
    /// Finds what the app and its spaces use, and makes it when it is needed for the first time.
    pub fn of(shelf: &Shelf) -> Result<Self> {
        if let Some(power) = Self::known(shelf) {
            return Ok(power);
        }
        let secret = random::<16>()?.iter().map(|b| format!("{b:02x}")).collect();
        // One that is free now will usually be free later. Whoever takes it can only stand in the way.
        let port = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?.local_addr()?.port();
        let power = Self { port, secret, how: String::new() };
        power.save(shelf)?;
        Ok(power)
    }

    pub fn known(shelf: &Shelf) -> Option<Self> {
        serde_json::from_slice(&fs::read(shelf.dir.join(FILE)).ok()?).ok()
    }

    pub fn save(&self, shelf: &Shelf) -> Result<()> {
        fs::create_dir_all(&shelf.dir)?;
        let (path, fresh) = (shelf.dir.join(FILE), shelf.dir.join(format!("{FILE}.new")));
        fs::write(&fresh, "")?;
        fs::set_permissions(&fresh, fs::Permissions::from_mode(0o600))?;
        fs::write(&fresh, serde_json::to_vec_pretty(self)?)?;
        Ok(fs::rename(fresh, path)?)
    }

    /// What the program of this crate needs behind the word `power` to become the service.
    pub fn word(&self) -> String {
        format!("{}:{}", self.port, self.secret)
    }

    fn parse(word: &str) -> Result<Self> {
        let parts = word.split_once(':').and_then(|(port, secret)| Some((port.parse().ok()?, secret)));
        let (port, secret) = parts.filter(|(_, secret)| secret.len() >= 32).context("This is not what the app said.")?;
        Ok(Self { port, secret: secret.into(), how: String::new() })
    }

    /// `from` is where the app has its end of the connection. Somebody in the middle, who passes everything on, needs a
    /// connection of their own to the service, and no two can begin at the same place at the same time.
    fn proof(&self, who: &str, from: SocketAddr, app: &[u8], service: &[u8]) -> [u8; 32] {
        let about = format!(" {who} {from} {} ", self.port);
        seal(self.secret.as_bytes(), &[VERSION, about.as_bytes(), app, service])
    }

    /// Finds the service, and makes sure that it is the right one.
    pub fn connect(&self) -> Result<(Service, TcpStream)> {
        let missing = || {
            let how = if self.how.is_empty() { "EmuPilot shows how." } else { &self.how };
            format!("The service with the rights of adb is not running. To start it: {how}")
        };
        let line = TcpStream::connect_timeout(&(Ipv4Addr::LOCALHOST, self.port).into(), PATIENCE);
        let line = line.ok().with_context(missing)?;
        let service = self.greet(&line).ok().flatten();
        let service = service.with_context(|| format!("Something else uses port {}. {}", self.port, missing()))?;
        line.set_read_timeout(None)?;
        Ok((service, line))
    }

    fn greet(&self, mut line: &TcpStream) -> Result<Option<Service>> {
        line.set_nodelay(true)?;
        let (from, mut brief) = (line.local_addr()?, Brief(line, Instant::now() + PATIENCE));
        let mine = random::<32>()?;
        line.write_all(&mine)?;
        let mut answer = [0; 64];
        brief.read_exact(&mut answer)?;
        let (theirs, proof) = answer.split_at(32);
        if !same(proof, &self.proof("service", from, &mine, theirs)) {
            return Ok(None);
        }
        line.write_all(&self.proof("app", from, &mine, theirs))?;
        let (kind, data) = receive(brief)?;
        Ok(if kind == kind::HELLO { Some(serde_json::from_slice(&data)?) } else { None })
    }

    /// Runs a command of the app itself to its end, with all the rights there are.
    pub fn run(&self, words: &[&str], input: &[u8]) -> Result<Answer> {
        let (_, line) = self.connect()?;
        let words = words.iter().map(|w| w.to_string()).collect();
        send(&line, kind::WISH, &serde_json::to_vec(&Wish { words, all: true, ..Wish::default() })?)?;
        thread::scope(|scope| {
            scope.spawn(|| {
                let mut pieces = input.chunks(LONGEST).chain([&[][..]]);
                pieces.try_for_each(|piece| send(&line, kind::INPUT, piece))
            });
            let mut answer = Answer { code: 0, output: Vec::new(), errors: Vec::new() };
            let mut hear = || loop {
                match receive(&line).context("The service was lost")? {
                    (kind::OUTPUT, data) => answer.output.extend(data),
                    (kind::ERRORS, data) => answer.errors.extend(data),
                    (kind::CODE, data) => return Ok(code_of(&data)),
                    (kind::FAILED, data) => return Err(anyhow!(String::from_utf8_lossy(&data).into_owned())),
                    _ => {}
                }
            };
            let result = hear();
            // Whatever is still being sent has nobody left to read it.
            let _ = line.shutdown(Shutdown::Both);
            answer.code = result?;
            Ok(answer)
        })
    }

    /// Ends the service.
    pub fn stop(&self) -> Result<()> {
        let (_, line) = self.connect()?;
        send(&line, kind::QUIT, &[])?;
        // It closes the line when it ends.
        let _ = receive(&line);
        Ok(())
    }

    /// Runs a command on the terminal, or the pipes, of this process. Gives its result. It begins in `folder`, or
    /// where this process is.
    pub fn relay(&self, words: Vec<String>, root: bool, folder: Option<PathBuf>) -> Result<i32> {
        let (service, line) = self.connect()?;
        if root && !service.is_root() {
            bail!("The service was not started by root, so there are only the rights of adb.");
        }
        // These are open for as long as the process lives, and never closed here.
        let [input, output] = [0, 1].map(|file| ManuallyDrop::new(unsafe { File::from_raw_fd(file) }));
        let terminal = pty::size(&*input).and_then(|_| pty::size(&*output));
        let env = std::env::var("TERM").ok().map(|term| ("TERM".to_string(), term));
        let folder = folder.or_else(|| std::env::current_dir().ok()).unwrap_or_default();
        let wish = Wish { words, folder, env: env.into_iter().collect(), terminal, all: root };
        send(&line, kind::WISH, &serde_json::to_vec(&wish)?)?;
        let raw = terminal.and_then(|_| pty::Raw::new(&input).ok());

        let writer = Arc::new(Shared(Mutex::new(line.try_clone()?)));
        if let Some(mut size) = terminal {
            let (writer, output) = (writer.clone(), output.try_clone()?);
            let tell = move |size| writer.send(kind::SIZE, &serde_json::to_vec(&size).unwrap_or_default());
            thread::spawn(move || {
                loop {
                    thread::sleep(Duration::from_millis(300));
                    let now = pty::size(&output).unwrap_or(size);
                    if now != size && tell(now).is_err() {
                        return;
                    }
                    size = now;
                }
            });
        }
        let input = input.try_clone()?;
        thread::spawn(move || {
            let _ = pour(input, |data| writer.send(kind::INPUT, data));
            writer.send(kind::INPUT, &[])
        });
        loop {
            let (kind, data) = receive(&line).context("The service was lost")?;
            let heard = match kind {
                kind::OUTPUT => feed(&mut io::stdout().lock(), &data),
                kind::ERRORS => feed(&mut io::stderr().lock(), &data),
                kind::CODE => return Ok(code_of(&data)),
                kind::FAILED => {
                    drop(raw);
                    eprintln!("on: {}", String::from_utf8_lossy(&data));
                    return Ok(127);
                }
                _ => true,
            };
            if !heard {
                // As for programs that write to a pipe which nobody reads any more.
                return Ok(128 + libc::SIGPIPE);
            }
        }
    }
}

fn code_of(data: &[u8]) -> i32 {
    data.try_into().map_or(125, i32::from_le_bytes)
}

/// Becomes the service. `word` is what the app said.
pub fn serve(word: &str) -> Result<()> {
    let power = Power::parse(word)?;
    let (user, program) = (unsafe { libc::getuid() }, std::env::current_exe()?);
    if cfg!(target_os = "android") && user % 100_000 >= 10_000 {
        bail!("Apps cannot start this. It takes the rights of adb, Shizuku or root.");
    }
    // One from before makes room, for example after an update of the app.
    let _ = power.stop();
    let started = Instant::now();
    let listener = loop {
        match TcpListener::bind((Ipv4Addr::LOCALHOST, power.port)) {
            Ok(listener) => break listener,
            Err(_) if started.elapsed() < PATIENCE => thread::sleep(Duration::from_millis(100)),
            Err(e) => {
                let older = "If it is an older EmuPilot, restart the device first.";
                return Err(e).with_context(|| format!("Something else uses port {}. {older}", power.port));
            }
        }
    };
    let whose = if user == 0 { "root" } else { "adb" };
    // Nobody may be left to read this, when one from before started it.
    let _ = writeln!(io::stdout(), "EmuPilot can use the rights of {whose} from now on, until the device restarts.");
    // The shell that started this may be closed, and the service goes on.
    match unsafe { libc::fork() } {
        -1 => return Err(io::Error::last_os_error().into()),
        0 => {}
        _ => return Ok(()),
    }
    pty::let_go();
    unsafe {
        libc::setsid();
        libc::signal(libc::SIGHUP, libc::SIG_IGN);
    }
    let _ = std::env::set_current_dir("/");
    leave_group();
    let service = Arc::new((power, Service { user, program }));
    let strangers = Arc::new(AtomicUsize::new(0));
    let mut gone = None::<Instant>;
    loop {
        if !is_wanted(&listener, Duration::from_secs(600)) {
            // The app was removed when its files are gone for long. After an update it starts this again by itself.
            gone = if service.1.program.exists() { None } else { gone.or(Some(Instant::now())) };
            if gone.is_some_and(|since| since.elapsed() > Duration::from_secs(24 * 3600)) {
                return Ok(());
            }
            continue;
        }
        let Ok((line, _)) = listener.accept() else { continue };
        // Whoever knows no secret cannot keep it busy.
        if strangers.fetch_add(1, Ordering::Relaxed) >= 64 {
            strangers.fetch_sub(1, Ordering::Relaxed);
            continue;
        }
        let (service, strangers) = (service.clone(), strangers.clone());
        thread::spawn(move || {
            let known = welcome(&line, &service.0, &service.1);
            strangers.fetch_sub(1, Ordering::Relaxed);
            if known.is_ok_and(|known| known) {
                let _ = act(line);
            }
        });
    }
}

/// Whether somebody knocks within some time.
fn is_wanted(listener: &TcpListener, time: Duration) -> bool {
    let mut poll = libc::pollfd { fd: listener.as_raw_fd(), events: libc::POLLIN, revents: 0 };
    unsafe { libc::poll(&mut poll, 1, time.as_millis() as i32) > 0 }
}

/// Android ends all that belongs to `adb` when debugging is turned off. This does not belong to it any more.
fn leave_group() {
    for group in ["/acct", "/dev/cg2_bpf", "/sys/fs/cgroup", "/dev/memcg/apps"] {
        let list = fs::OpenOptions::new().append(true).open(Path::new(group).join("cgroup.procs"));
        let _ = list.and_then(|mut list| write!(list, "{}", std::process::id()));
    }
}

/// Finds out whether somebody knows the secret.
fn welcome(mut line: &TcpStream, power: &Power, service: &Service) -> io::Result<bool> {
    line.set_nodelay(true)?;
    let (from, mut brief) = (line.peer_addr()?, Brief(line, Instant::now() + PATIENCE));
    let mut theirs = [0; 32];
    brief.read_exact(&mut theirs)?;
    let mine = random::<32>()?;
    line.write_all(&[mine, power.proof("service", from, &theirs, &mine)].concat())?;
    let mut proof = [0; 32];
    brief.read_exact(&mut proof)?;
    if !same(&proof, &power.proof("app", from, &theirs, &mine)) {
        return Ok(false);
    }
    send(line, kind::HELLO, &serde_json::to_vec(service)?)?;
    line.set_read_timeout(None)?;
    Ok(true)
}

/// Keeps only the rights of `adb`. Does nothing that would be forbidden between `fork` and `execve`.
fn leave_root() -> io::Result<()> {
    const ADB: u32 = 2000;
    // Those that the shell of adb is in: input, log, files on the card, networks, and the list of all processes.
    const GROUPS: [libc::gid_t; 14] =
        [1004, 1007, 1011, 1015, 1028, 1078, 1079, 3001, 3002, 3003, 3006, 3009, 3011, 3012];
    let done = |result: i32| sys::check(result).map(drop).map_err(io::Error::from_raw_os_error);
    unsafe {
        // Programs may open their terminal again by its name.
        if libc::isatty(0) == 1 {
            libc::fchown(0, ADB, u32::MAX);
        }
        done(libc::setgroups(GROUPS.len() as _, GROUPS.as_ptr()))?;
        done(libc::setresgid(ADB, ADB, ADB))?;
        done(libc::setresuid(ADB, ADB, ADB))?;
        if libc::access(c".".as_ptr(), libc::X_OK) != 0 {
            libc::chdir(c"/".as_ptr());
        }
    }
    Ok(())
}

/// Does what somebody wants who knows the secret.
fn act(line: TcpStream) -> io::Result<()> {
    let wish: Wish = match receive(&line)? {
        (kind::WISH, data) => serde_json::from_slice(&data)?,
        (kind::QUIT, _) => std::process::exit(0),
        _ => return Ok(()),
    };
    let shell = ["/system/bin/sh", "/bin/sh"].into_iter().find(|s| Path::new(s).exists()).unwrap_or("sh");
    let mut words = wish.words.iter().map(String::as_str);
    let program = words.next().unwrap_or(shell);
    let mut command = Command::new(program);
    command.args(words).envs(wish.env);
    // Where the caller is may be hidden from this one.
    let folder = Some(&wish.folder).filter(|folder| sys::can(&sys::c(folder.as_os_str().as_encoded_bytes()), libc::X_OK));
    command.current_dir(folder.map_or(Path::new("/"), |folder| folder));
    let leaves = !wish.all && unsafe { libc::getuid() } == 0;
    let begin = move || {
        unsafe { libc::signal(libc::SIGHUP, libc::SIG_DFL) };
        if leaves { leave_root() } else { Ok(()) }
    };
    unsafe { command.pre_exec(begin) };
    let started = match wish.terminal {
        Some(size) => pty::open(size).and_then(|(screen, terminal)| {
            pty::attach(&mut command, terminal)?;
            Ok((command.spawn()?, Some(screen)))
        }),
        None => pty::pipes(command.process_group(0)).spawn().map(|child| (child, None)),
    };
    // It holds the terminal on the side of the programs, which would never seem to end.
    drop(command);
    match started {
        Ok((child, screen)) => carry(line, child, screen),
        Err(e) => {
            let why = match e.kind() {
                io::ErrorKind::NotFound => format!("There is no program '{program}' on this device."),
                _ => format!("{program} cannot be started: {e}"),
            };
            send(&line, kind::FAILED, why.as_bytes())
        }
    }
}

/// Carries everything between a program and whoever wanted it, until it ends.
fn carry(line: TcpStream, mut child: Child, screen: Option<File>) -> io::Result<()> {
    type Source = Box<dyn Read + Send>;
    type Target = Box<dyn Write + Send>;
    let group = child.id() as i32;
    let reader = line.try_clone()?;
    let writer = Arc::new(Shared(Mutex::new(line)));
    let (mut to, from): (Option<Target>, Vec<(u8, Source)>) = match &screen {
        Some(screen) => (Some(Box::new(screen.try_clone()?)), vec![(kind::OUTPUT, Box::new(screen.try_clone()?))]),
        None => {
            let output = child.stdout.take().map(|output| (kind::OUTPUT, Box::new(output) as Source));
            let errors = child.stderr.take().map(|errors| (kind::ERRORS, Box::new(errors) as Source));
            (child.stdin.take().map(|to| Box::new(to) as Target), output.into_iter().chain(errors).collect())
        }
    };
    let (ended, ends) = mpsc::channel();
    let said = Arc::new(AtomicUsize::new(0));
    let mut left = from.len();
    for (kind, from) in from {
        let (writer, ended, said) = (writer.clone(), ended.clone(), said.clone());
        thread::spawn(move || {
            let _ = pour(from, |data| {
                said.fetch_add(1, Ordering::Relaxed);
                writer.send(kind, data)
            });
            ended.send(())
        });
    }
    let done = Arc::new(Mutex::new(false));
    let is_done = done.clone();
    thread::spawn(move || {
        while let Ok((kind, data)) = receive(&reader) {
            match (kind, &screen) {
                // The end of the input. In a terminal, that is a key.
                (kind::INPUT, None) if data.is_empty() => to = None,
                (kind::INPUT, _) if to.as_mut().is_some_and(|to| !feed(to, &data)) => to = None,
                (kind::SIZE, Some(screen)) => {
                    let _ = serde_json::from_slice(&data).map(|size| pty::resize(screen, size));
                }
                _ => {}
            }
        }
        // Whoever wanted this is gone. The number of the group is good for as long as nobody has asked how it ended.
        for signal in [libc::SIGHUP, libc::SIGKILL] {
            let done = is_done.lock().unwrap_or_else(|e| e.into_inner());
            if *done {
                return;
            }
            unsafe { libc::kill(-group, signal) };
            drop(done);
            thread::sleep(Duration::from_secs(2));
        }
    });
    wait_for(group);
    let status = {
        let mut done = done.lock().unwrap_or_else(|e| e.into_inner());
        *done = true;
        child.wait()?
    };
    // All it said has to arrive. What it left in the background may talk for ever, but not to this one.
    let mut before = said.load(Ordering::Relaxed);
    while left > 0 {
        let now = said.load(Ordering::Relaxed);
        match ends.recv_timeout(Duration::from_millis(500)) {
            Ok(()) => left -= 1,
            Err(_) if now == before => break,
            Err(_) => before = now,
        }
    }
    writer.send(kind::CODE, &result_of(status).to_le_bytes())?;
    writer.0.lock().unwrap_or_else(|e| e.into_inner()).shutdown(Shutdown::Both)
}

/// Waits for the end of a process, and leaves its number in use.
fn wait_for(process: i32) {
    let mut info: libc::siginfo_t = unsafe { std::mem::zeroed() };
    let mut wait = || unsafe { libc::waitid(libc::P_PID, process as _, &mut info, libc::WEXITED | libc::WNOWAIT) };
    while wait() != 0 && sys::errno() == libc::EINTR {}
}

fn result_of(status: ExitStatus) -> i32 {
    status.code().unwrap_or_else(|| 128 + status.signal().unwrap_or(0))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn seals_are_those_of_the_standard() {
        let hex = |bytes: [u8; 32]| bytes.iter().map(|b| format!("{b:02x}")).collect::<String>();
        // RFC 4231, the second and the sixth.
        assert_eq!(
            hex(seal(b"Jefe", &[b"what do ya want ", b"for nothing?"])),
            "5bdcc146bf60754e6a042426089575c75a003f089d2739839dec58b964ec3843"
        );
        assert_eq!(
            hex(seal(&[0xaa; 131], &[b"Test Using Larger Than Block-Size Key - Hash Key First"])),
            "60e431591ee0b67f0d8a26aacbf5b77f8e0bc6213728c5140546040f0ee37f54"
        );
    }

    fn free() -> (TcpListener, Power) {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        (listener, Power { port, secret: "0123456789abcdef0123456789abcdef".into(), how: "Do this.".into() })
    }

    /// A service in this process.
    fn service() -> Power {
        let (listener, power) = free();
        begin(listener, power.clone());
        power
    }

    fn begin(listener: TcpListener, theirs: Power) {
        thread::spawn(move || {
            for line in listener.incoming().flatten() {
                let (theirs, service) = (theirs.clone(), Service { user: 2000, program: "/x".into() });
                thread::spawn(move || welcome(&line, &theirs, &service).is_ok_and(|known| known).then(|| act(line)));
            }
        });
    }

    /// Carries everything from one to the other and back.
    fn join(one: TcpStream, two: TcpStream) {
        let (mut from, mut to) = (one.try_clone().unwrap(), two.try_clone().unwrap());
        thread::spawn(move || io::copy(&mut from, &mut to));
        let _ = io::copy(&mut &two, &mut &one);
        let _ = one.shutdown(Shutdown::Both);
    }

    #[test]
    fn commands_run_to_their_end() {
        let power = service();
        assert_eq!(power.connect().unwrap().0, Service { user: 2000, program: "/x".into() });
        let answer = power.run(&["sh", "-c", "tr a-c x-z; echo bad >&2; exit 3"], b"abc").unwrap();
        assert_eq!(answer, Answer { code: 3, output: b"xyz".to_vec(), errors: b"bad\n".to_vec() });
        assert!(answer.text().unwrap_err().to_string().ends_with("failed with 3. bad"));
        let much = vec![7; 3 << 20];
        assert_eq!(power.run(&["cat"], &much).unwrap().output, much);
        // The input may be more than anybody wants to read.
        assert_eq!(power.run(&["true"], &much).unwrap().code, 0);
        assert_eq!(power.run(&["sh", "-c", "kill -9 $$"], b"").unwrap().code, 137);
        assert!(power.run(&["no-such-thing"], b"").unwrap_err().to_string().contains("no program 'no-such-thing'"));
        // What stays in the background does not hold it up.
        let started = Instant::now();
        assert_eq!(power.run(&["sh", "-c", "sleep 30 & echo done"], b"").unwrap().output, b"done\n");
        assert!(started.elapsed() < Duration::from_secs(10));
    }

    #[test]
    fn strangers_get_nothing() {
        let power = service();
        let stranger = Power { secret: "f".repeat(32), ..power.clone() };
        assert!(stranger.run(&["true"], b"").unwrap_err().to_string().contains("Something else uses port"));
        // Somebody in the middle, at another port, passes everything on.
        let middle = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let fooled = Power { port: middle.local_addr().unwrap().port(), ..power.clone() };
        thread::spawn(move || {
            let (one, _) = middle.accept().unwrap();
            join(one, TcpStream::connect((Ipv4Addr::LOCALHOST, power.port)).unwrap());
        });
        assert!(fooled.connect().is_err());
        let nobody = Power { port: 1, ..stranger };
        assert!(nobody.connect().unwrap_err().to_string().ends_with("is not running. To start it: Do this."));
    }

    #[test]
    fn nobody_gets_between_the_two_by_being_there_first() {
        // Somebody takes the port before the service is there, keeps the app waiting, and makes room for the service.
        let (stranger, power) = free();
        let app = power.clone();
        let asked = thread::spawn(move || app.connect().map(|(service, _)| service));
        let (one, _) = stranger.accept().unwrap();
        drop(stranger);
        // Programs that other tests start at this moment keep the port for a little longer.
        let listener = loop {
            match TcpListener::bind((Ipv4Addr::LOCALHOST, power.port)) {
                Ok(listener) => break listener,
                Err(_) => thread::sleep(Duration::from_millis(10)),
            }
        };
        begin(listener, power.clone());
        let two = TcpStream::connect((Ipv4Addr::LOCALHOST, power.port)).unwrap();
        thread::spawn(|| join(one, two));
        assert!(asked.join().unwrap().is_err());
        assert!(power.connect().is_ok(), "without anybody in between it works");
    }

    #[test]
    fn who_talks_slowly_is_not_waited_for() {
        let (listener, _) = free();
        let mut one = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        let (two, _) = listener.accept().unwrap();
        thread::spawn(move || {
            while one.write_all(b"x").is_ok() {
                thread::sleep(Duration::from_millis(20));
            }
        });
        let started = Instant::now();
        let error = Brief(&two, started + Duration::from_millis(200)).read_exact(&mut [0; 1000]).unwrap_err();
        assert!(matches!(error.kind(), io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock), "{error}");
        assert!(started.elapsed() < Duration::from_secs(5));
    }

    #[test]
    fn the_word_carries_all_that_is_needed() {
        let shelf = Shelf::new(std::env::temp_dir().join(format!("emupilot-power-{}", uuid::Uuid::new_v4())));
        assert_eq!(Power::known(&shelf), None);
        let power = Power::of(&shelf).unwrap();
        assert_eq!(Power::of(&shelf).unwrap(), power);
        assert_eq!(Power::parse(&power.word()).unwrap(), power);
        assert!(Power::parse("1234:short").is_err() && Power::parse("x").is_err());
        let mode = shelf.dir.join(FILE).metadata().unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
        fs::remove_dir_all(shelf.dir).unwrap();
    }
}
