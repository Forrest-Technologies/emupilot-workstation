//! What the system calls of a space mean on the device.

use std::{ffi::CString, fs::File, os::fd::FromRawFd, rc::Rc};

use crate::{
    elf::{self, Start},
    filter::{FACCESSAT2, FCHMODAT2, IO_URING_SETUP, LANDLOCK_CREATE_RULESET, OPENAT2},
    load::{DESK, Part, Program},
    sys::{self, Errno, Fd, Regs, Stat, trace},
    trace::{Thread, Tracer, search},
    tree::{Asker, Place, Tree},
    users::{Ids, User},
};

/// How a system call goes on.
pub(crate) enum Step {
    /// The kernel does what it says.
    Go,
    /// It is answered already.
    Done(i64),
    /// The kernel does what it says now, and then there is more to do. The paths are those root must be able to use.
    Then(After, Vec<CString>),
}

pub(crate) enum After {
    Nothing,
    /// A program that could not be started.
    Start,
    /// A new file belongs to whoever made it.
    Owner(CString),
    /// What only a real root can do has worked as far as the space is concerned.
    Pretend,
    /// Android has no second names for files, so the new one becomes a copy.
    Link(CString, CString),
    /// The name of a socket goes through this folder, which has to stay open until the kernel is done with it.
    Socket { _folder: Option<Fd> },
    /// The kernel tells a program the name of a socket.
    Name { at: u64, length_at: u64, room: usize },
    /// The kernel tells a program which processors it can use.
    Cpus { at: u64, room: usize },
    /// The kernel tells a program who is at the other end of a socket.
    Peer(u64),
}

pub(crate) struct Pending {
    /// The kernel is going to stop at the beginning of the call as well, before it stops at the end.
    pub twice: bool,
    pub before: Regs,
    pub after: After,
    pub paths: Vec<CString>,
}

/// Memory of a thread for what the kernel should read instead of what the thread wrote.
///
/// Every program gets some of its own for that when it is loaded. Only when that is used up, it has to be the memory
/// below the stack, which is small in some programs.
struct Scratch {
    thread: i32,
    /// What is free of its part of that memory.
    desk: (u64, u64),
    stack: u64,
    used: bool,
}

impl Scratch {
    fn put(&mut self, data: &[u8]) -> Result<u64, Errno> {
        let size = (data.len() as u64).next_multiple_of(16);
        let (from, to) = self.desk;
        // The program may have removed it.
        if from + size <= to && sys::write(self.thread, from, data).is_ok() {
            self.desk.0 += size;
            self.used = true;
            return Ok(from);
        }
        self.stack = (self.stack & !15) - size;
        if sys::write(self.thread, self.stack, data).is_err() {
            // The stack of a program grows only when it is written to in this way.
            trace::poke(self.thread, self.stack, 0)?;
            sys::write(self.thread, self.stack, data)?;
        }
        Ok(self.stack)
    }

    fn text(&mut self, text: &[u8]) -> Result<u64, Errno> {
        self.put(&[text, b"\0"].concat())
    }
}

/// A file that a system call asks about, as the tracer reaches it.
struct Asked {
    path: CString,
    follow: bool,
    /// The program has it open, and did not name it.
    open: bool,
}

/// What is about to run.
struct Launch {
    tree: Rc<Tree>,
    user: User,
    place: Place,
    /// Its path as it was asked for.
    given: Vec<u8>,
    /// Arguments and environment, when they are others than those in the memory of the thread.
    words: Option<Vec<Vec<u8>>>,
    env: Option<Vec<Vec<u8>>>,
    /// Where it begins on the device, when the thread is somewhere else.
    folder: Option<Vec<u8>>,
}

const PATH_MAX: usize = libc::PATH_MAX as usize;
/// The longest argument that the kernel takes.
const TEXT_MAX: usize = 1 << 17;
/// The longest name of a socket, with the zero behind it.
const SOCKET_NAME: usize = 108;
/// How far away a port is that may be used instead of one that only root may use.
const PORT_SHIFT: u16 = 8000;

fn followed(flags: u64) -> bool {
    flags as i32 & libc::AT_SYMLINK_NOFOLLOW == 0
}

fn may_be_empty(flags: u64) -> bool {
    flags as i32 & libc::AT_EMPTY_PATH != 0
}

fn is(stat: &Stat, kind: u32) -> bool {
    stat.kind() == kind
}

/// Opens a program for the tracer. Whoever may run one may not always read it.
fn open(place: &Place, stat: &Stat, mine: bool) -> Result<File, Errno> {
    let path = place.c_host();
    let open = || {
        let file = unsafe { libc::open(path.as_ptr(), libc::O_RDONLY | libc::O_CLOEXEC) };
        sys::check(file).map(|file| unsafe { File::from_raw_fd(file as i32) })
    };
    match open() {
        Err(libc::EACCES) if mine => {
            let mode = stat.mode & 0o7777;
            sys::chmod(&path, mode | 0o400)?;
            let file = open();
            sys::chmod(&path, mode)?;
            file
        }
        other => other,
    }
}

/// The pointers of a list that ends with a zero, such as the arguments of a program.
fn list(thread: i32, mut at: u64) -> Result<Vec<u64>, Errno> {
    let mut all = Vec::new();
    let mut piece = [0; 4096];
    while at != 0 {
        let n = (4096 - at as usize % 4096).next_multiple_of(8).min(4096);
        let n = sys::read_into(thread, at, &mut piece[..n])? / 8 * 8;
        if n == 0 {
            return Err(libc::EFAULT);
        }
        for word in piece[..n].as_chunks::<8>().0 {
            match u64::from_le_bytes(*word) {
                0 => return Ok(all),
                word => all.push(word),
            }
        }
        at += n as u64;
    }
    Ok(all)
}

fn number(thread: i32, at: u64) -> Result<u32, Errno> {
    let mut bytes = [0; 4];
    if sys::read_into(thread, at, &mut bytes)? != 4 {
        return Err(libc::EFAULT);
    }
    Ok(u32::from_le_bytes(bytes))
}

fn numbers(all: &[u32]) -> Vec<u8> {
    all.iter().flat_map(|n| n.to_le_bytes()).collect()
}

/// The path in the address of a socket.
fn socket_name(address: &[u8]) -> &[u8] {
    let name = &address[2..];
    &name[..name.iter().position(|b| *b == 0).unwrap_or(name.len())]
}

/// This device, or any address of it.
fn is_here(address: &[u8]) -> bool {
    const MAPPED: [u8; 13] = [0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 255, 255, 127];
    match i32::from(address[0]) {
        libc::AF_INET => matches!(address[4], 0 | 127),
        _ => address.len() >= 24 && (address[8..23] == [0; 15] || address[8..21] == MAPPED),
    }
}

impl Tracer {
    pub(crate) fn state(&self, thread: i32) -> Result<&Thread, Errno> {
        self.threads.get(&thread).ok_or(libc::ESRCH)
    }

    fn program_of(&self, process: i32) -> Option<Vec<u8>> {
        let direct = self.threads.get(&process).filter(|t| t.process == process);
        direct.or_else(|| self.threads.values().find(|t| t.process == process)).map(|t| t.program.to_vec())
    }

    fn find(&self, tree: &Tree, thread: i32, base: &[u8], path: &[u8], follow: bool) -> Result<Place, Errno> {
        let program = |process| self.program_of(process);
        tree.resolve(&Asker { process: self.state(thread)?.process, thread, program: &program }, base, path, follow)
    }

    /// Finds the file that a thread means with a path and the folder it is relative to.
    fn place(&self, thread: i32, folder: u64, path: &[u8], follow: bool) -> Result<Place, Errno> {
        let place = self.place_of(thread, folder, path, follow)?;
        self.reach(thread, &place.guest)?;
        Ok(place)
    }

    /// Whether a thread gets through all folders on the way to a file.
    ///
    /// The kernel does not know that there are different users in a space, so it would let all of them do everything.
    /// This keeps those who are not root from breaking things by accident. It is no protection from programs that try.
    fn reach(&self, thread: i32, guest: &[u8]) -> Result<(), Errno> {
        let Thread { tree, user, .. } = self.state(thread)?;
        if user.is_root() {
            return Ok(());
        }
        let folders = guest.iter().enumerate().skip(1).filter(|(_, b)| **b == b'/').map(|(at, _)| &guest[..at]);
        for folder in folders {
            let host = sys::c(tree.host(folder));
            // Everybody may go through nearly all of them.
            if sys::stat(&host, true).is_ok_and(|stat| stat.mode & 1 == 0) {
                self.permit(thread, &host, libc::X_OK)?;
            }
        }
        Ok(())
    }

    /// Whether a thread may use a file, for all that is not up to the kernel.
    fn permit(&self, thread: i32, host: &CString, how: i32) -> Result<(), Errno> {
        let user = &self.state(thread)?.user;
        if user.is_root() || how == 0 {
            return Ok(());
        }
        let (stat, mine) = self.look(thread, host, false)?;
        // Links that are left are those in /proc, and what they lead to is open already.
        let may = !mine || is(&stat, libc::S_IFLNK) || user.may(stat.mode, stat.user, stat.group, how as u32, true);
        if may { Ok(()) } else { Err(libc::EACCES) }
    }

    /// Whether a thread may add a file to a folder, or take one away.
    fn permit_change(&self, thread: i32, place: &Place) -> Result<(), Errno> {
        let Thread { tree, user, .. } = self.state(thread)?;
        if user.is_root() {
            return Ok(());
        }
        let end = place.guest.iter().rposition(|b| *b == b'/').unwrap_or(0);
        let folder = sys::c(tree.host(&place.guest[..end]));
        self.permit(thread, &folder, libc::W_OK | libc::X_OK)?;
        let (parent, mine) = self.look(thread, &folder, true)?;
        // In folders such as /tmp, everybody can only take away what is their own.
        if mine && place.exists && parent.mode & libc::S_ISVTX != 0 {
            let owner = self.look(thread, &place.c_host(), false)?.0.user;
            if ![parent.user, owner].contains(&user.user.effective) {
                return Err(libc::EPERM);
            }
        }
        Ok(())
    }

    /// Whether a thread may change what is known about a file.
    fn permit_owner(&self, thread: i32, host: &CString) -> Result<(), Errno> {
        let user = &self.state(thread)?.user;
        let may = user.is_root() || {
            let (stat, mine) = self.look(thread, host, false)?;
            !mine || stat.user == user.user.effective
        };
        if may { Ok(()) } else { Err(libc::EPERM) }
    }

    fn place_of(&self, thread: i32, folder: u64, path: &[u8], follow: bool) -> Result<Place, Errno> {
        let tree = &self.state(thread)?.tree;
        if path.starts_with(b"/") {
            return self.find(tree, thread, b"/", path, follow);
        }
        let base = sys::readlink(&self.file(thread, folder)).map_err(|_| libc::EBADF)?;
        match tree.guest(&base) {
            Some(base) => self.find(tree, thread, &base, path, follow),
            None if path.is_empty() => Err(libc::ENOENT),
            // A folder that is nowhere in the space, such as one that was deleted. The kernel knows it.
            None if base.starts_with(b"/") => {
                let host = [&base[..], b"/", path].concat();
                Ok(Place { guest: host.clone(), host, exists: true, plain: true })
            }
            None => Err(libc::ENOTDIR),
        }
    }

    /// Lets the kernel use the file at `place` instead of what argument `index` says.
    fn put(&self, regs: &mut Regs, index: usize, place: &Place, scratch: &mut Scratch) -> Result<(), Errno> {
        if !place.plain {
            regs.x[index] = scratch.text(&place.host)?;
        }
        Ok(())
    }

    /// A file as the space sees it: what belongs to the app belongs to root there, or to whom it was given. Also says
    /// whether it belongs to the app.
    fn look(&self, thread: i32, path: &CString, follow: bool) -> Result<(Stat, bool), Errno> {
        let Thread { tree, user, .. } = self.state(thread)?;
        self.look_as(tree, user, path, follow)
    }

    fn look_as(&self, tree: &Tree, user: &User, path: &CString, follow: bool) -> Result<(Stat, bool), Errno> {
        let mut stat = sys::stat(path, follow)?;
        let mine = stat.user == self.me.0;
        if mine {
            (stat.user, stat.group) = sys::owner(path, follow).unwrap_or_else(|| {
                let own = || {
                    // Open files are found by their number.
                    let link = path.to_bytes().starts_with(b"/proc/").then(|| sys::readlink(path).ok()).flatten();
                    tree.has(link.as_deref().unwrap_or(path.to_bytes()))
                };
                // Links, sockets and pipes cannot carry a mark, so they belong to whoever could have made them there.
                let unmarked = || {
                    let bytes = path.to_bytes();
                    let at = bytes.iter().rposition(|b| *b == b'/').unwrap_or(0);
                    let folder = || self.look_as(tree, user, &sys::c(&bytes[..at]), true).ok();
                    [libc::S_IFLNK, libc::S_IFSOCK, libc::S_IFIFO].iter().any(|kind| is(&stat, *kind))
                        && folder().is_some_and(|(folder, mine)| {
                            mine && user.may(folder.mode, folder.user, folder.group, libc::W_OK as u32, true)
                        })
                };
                // Terminals belong to whoever uses them, and so does what the device shares.
                match () {
                    _ if is(&stat, libc::S_IFCHR) => (user.user.effective, 5),
                    _ if user.is_root() || own() && !unmarked() => tree.owner,
                    _ => (user.user.effective, user.group.effective),
                }
            });
        }
        Ok((stat, mine))
    }

    /// An open file, or the folder a thread is in.
    fn file(&self, thread: i32, file: u64) -> CString {
        match file as i32 {
            libc::AT_FDCWD => sys::c(format!("/proc/{thread}/cwd")),
            file => sys::c(format!("/proc/{thread}/fd/{file}")),
        }
    }

    /// The file of the arguments `folder`, `path` and `flags`, which several calls have.
    fn asked(&self, thread: i32, folder: u64, path: u64, flags: u64) -> Result<Asked, Errno> {
        let empty = may_be_empty(flags);
        let text = if path == 0 && empty { Vec::new() } else { sys::read_text(thread, path, PATH_MAX)? };
        if text.is_empty() && empty {
            return Ok(Asked { path: self.file(thread, folder), follow: true, open: true });
        }
        let place = self.place(thread, folder, &text, followed(flags))?;
        if !place.exists {
            return Err(libc::ENOENT);
        }
        // Links are followed already, but for those that only the kernel can follow.
        let follow = followed(flags) && place.guest.starts_with(b"/proc/") || place.host.ends_with(b"/");
        Ok(Asked { path: place.c_host(), follow, open: false })
    }

    /// Decides what a system call means. The registers may be changed for the kernel.
    pub(crate) fn enter(&mut self, thread: i32, regs: &mut Regs) -> Result<Step, Errno> {
        let slot = self.desks.trailing_ones();
        let desk = match self.state(thread)?.desk {
            Some(at) if slot < u64::BITS => (at + u64::from(slot) * DESK, at + u64::from(slot + 1) * DESK),
            _ => (0, 0),
        };
        let mut scratch = Scratch { thread, desk, stack: regs.sp, used: false };
        let step = self.decide(thread, regs, &mut scratch)?;
        if scratch.used && matches!(step, Step::Then(..)) {
            // Nobody else may write there until the kernel has read it.
            self.desks |= 1 << slot;
            self.threads.get_mut(&thread).ok_or(libc::ESRCH)?.slot = Some(slot);
        }
        Ok(step)
    }

    fn decide(&mut self, thread: i32, regs: &mut Regs, scratch: &mut Scratch) -> Result<Step, Errno> {
        let call = regs.call();
        let a: [u64; 6] = regs.x[..6].try_into().unwrap();
        let here = libc::AT_FDCWD as u64;
        let text = |at: u64| sys::read_text(thread, at, PATH_MAX);
        let state = self.threads.get_mut(&thread).ok_or(libc::ESRCH)?;
        if let Some(answer) = state.user.answer(call, &a) {
            return answer.map(Step::Done);
        }
        if call != libc::SYS_prctl {
            state.loading = None;
        }
        let root = state.user.is_root();
        let powerful = state.user.is_powerful();
        let owned = (state.user.user.files, state.user.group.files) != (0, 0);
        let new_owner = |place: &Place| if owned { After::Owner(place.c_host()) } else { After::Nothing };
        match call {
            libc::SYS_openat => {
                let flags = a[2] as i32;
                let new = flags & libc::O_CREAT != 0;
                let follow = flags & libc::O_NOFOLLOW == 0 && !(new && flags & libc::O_EXCL != 0);
                let place = self.place(thread, a[0], &text(a[1])?, follow)?;
                if !place.exists && !new {
                    return Err(libc::ENOENT);
                }
                let host = place.c_host();
                let how = match flags & libc::O_ACCMODE {
                    _ if flags & libc::O_PATH != 0 => 0,
                    libc::O_RDONLY if flags & libc::O_TRUNC == 0 => libc::R_OK,
                    libc::O_WRONLY => libc::W_OK,
                    _ => libc::R_OK | libc::W_OK,
                };
                if place.exists {
                    self.permit(thread, &host, how)?;
                } else {
                    self.permit_change(thread, &place)?;
                }
                if place.plain && place.exists && (!root || sys::can(&host, how)) {
                    return Ok(Step::Go);
                }
                self.put(regs, 1, &place, scratch)?;
                let after = if place.exists { After::Nothing } else { new_owner(&place) };
                Ok(Step::Then(after, vec![host]))
            }
            libc::SYS_newfstatat | libc::SYS_fstat => {
                let (asked, to) = match call {
                    libc::SYS_fstat => (Asked { path: self.file(thread, a[0]), follow: true, open: true }, a[1]),
                    _ => (self.asked(thread, a[0], a[1], a[3])?, a[2]),
                };
                let (stat, _) = match self.look(thread, &asked.path, asked.follow) {
                    Err(libc::ENOENT) if asked.open => return Err(libc::EBADF),
                    other => other?,
                };
                // Laid out as the kernel writes it, without gaps.
                let bytes = unsafe { std::slice::from_raw_parts((&raw const stat).cast::<u8>(), size_of::<Stat>()) };
                sys::write(thread, to, bytes)?;
                Ok(Step::Done(0))
            }
            libc::SYS_statx => {
                let asked = self.asked(thread, a[0], a[1], a[2])?;
                let nofollow = if asked.follow { 0 } else { libc::AT_SYMLINK_NOFOLLOW };
                let flags = a[2] as i32 & !(libc::AT_EMPTY_PATH | libc::AT_SYMLINK_NOFOLLOW) | nofollow;
                let mut found = [0u32; 64];
                let (path, to) = (asked.path.as_ptr(), found.as_mut_ptr());
                let result = unsafe { libc::syscall(libc::SYS_statx, libc::AT_FDCWD, path, flags, a[3] as u32, to) };
                match sys::check(result as i64) {
                    Err(libc::ENOENT) if asked.open => return Err(libc::EBADF),
                    other => other?,
                };
                // User and group are the sixth and seventh number.
                if found[5] == self.me.0 {
                    let (stat, _) = self.look(thread, &asked.path, asked.follow)?;
                    (found[5], found[6]) = (stat.user, stat.group);
                }
                sys::write(thread, a[4], &numbers(&found))?;
                Ok(Step::Done(0))
            }
            libc::SYS_faccessat | FACCESSAT2 => {
                let flags = if call == FACCESSAT2 { a[3] } else { 0 };
                let how = a[2] as i32;
                if how & !7 != 0 {
                    return Err(libc::EINVAL);
                }
                let asked = self.asked(thread, a[0], a[1], flags)?;
                let (stat, mine) = self.look(thread, &asked.path, asked.follow)?;
                let effective = flags as i32 & sys::AT_EACCESS != 0;
                if mine {
                    let user = &self.state(thread)?.user;
                    let may = user.may(stat.mode, stat.user, stat.group, how as u32, effective);
                    return if may { Ok(Step::Done(0)) } else { Err(libc::EACCES) };
                }
                // Files of the device are only there for what the app may do with them.
                if sys::can(&asked.path, how) { Ok(Step::Done(0)) } else { Err(sys::errno()) }
            }
            libc::SYS_readlinkat => {
                let path = text(a[1])?;
                let to = if path.is_empty() {
                    let link = sys::readlink(&self.file(thread, a[0])).map_err(|_| libc::EBADF)?;
                    sys::readlink(&sys::c(link))?
                } else {
                    let place = self.place(thread, a[0], &path, false)?;
                    let program = |process| self.program_of(process);
                    let Thread { process, tree, .. } = self.state(thread)?;
                    tree.link(&Asker { process: *process, thread, program: &program }, &place)?
                };
                let room = usize::try_from(a[3] as i32).ok().filter(|n| *n > 0).ok_or(libc::EINVAL)?;
                let length = to.len().min(room);
                sys::write(thread, a[2], &to[..length])?;
                Ok(Step::Done(length as i64))
            }
            libc::SYS_getcwd => {
                let host = sys::readlink(&self.file(thread, here))?;
                if host.ends_with(b" (deleted)") && sys::stat(&sys::c(&host[..]), false).is_err() {
                    return Err(libc::ENOENT);
                }
                let mut guest = self.state(thread)?.tree.guest(&host).ok_or(libc::ENOENT)?;
                guest.push(0);
                if guest.len() as u64 > a[1] {
                    return Err(libc::ERANGE);
                }
                sys::write(thread, a[0], &guest)?;
                Ok(Step::Done(guest.len() as i64))
            }
            libc::SYS_execve => self.start(thread, regs, [0, 1], scratch),
            libc::SYS_execveat => self.start(thread, regs, [1, 2], scratch),
            libc::SYS_chdir | libc::SYS_statfs | libc::SYS_truncate => {
                let place = self.place(thread, here, &text(a[0])?, true)?;
                let how = match call {
                    libc::SYS_chdir => libc::X_OK,
                    libc::SYS_truncate => libc::W_OK,
                    _ => 0,
                };
                if place.exists {
                    self.permit(thread, &place.c_host(), how)?;
                }
                self.put(regs, 0, &place, scratch)?;
                Ok(Step::Then(After::Nothing, vec![place.c_host()]))
            }
            libc::SYS_inotify_add_watch => {
                let follow = a[2] as u32 & libc::IN_DONT_FOLLOW == 0;
                let place = self.place(thread, here, &text(a[1])?, follow)?;
                self.put(regs, 1, &place, scratch)?;
                Ok(Step::Then(After::Nothing, vec![]))
            }
            libc::SYS_mkdirat => {
                let place = self.place(thread, a[0], &text(a[1])?, false)?;
                if !place.exists {
                    self.permit_change(thread, &place)?;
                }
                self.put(regs, 1, &place, scratch)?;
                Ok(Step::Then(new_owner(&place), vec![place.c_host()]))
            }
            libc::SYS_mknodat => {
                let place = self.place(thread, a[0], &text(a[1])?, false)?;
                if !place.exists {
                    self.permit_change(thread, &place)?;
                }
                self.put(regs, 1, &place, scratch)?;
                let kind = a[2] as u32 & libc::S_IFMT;
                if root && (kind == libc::S_IFCHR || kind == libc::S_IFBLK) {
                    // Only a real root can make devices. Installers want to see that something is there.
                    (regs.x[2], regs.x[3]) = (a[2] & 0o7777 | u64::from(libc::S_IFREG), 0);
                }
                Ok(Step::Then(new_owner(&place), vec![place.c_host()]))
            }
            libc::SYS_unlinkat => {
                let place = self.place(thread, a[0], &text(a[1])?, false)?;
                if self.state(thread)?.tree.is_mount(&place.guest) {
                    return Err(libc::EBUSY);
                }
                if place.exists {
                    self.permit_change(thread, &place)?;
                }
                self.put(regs, 1, &place, scratch)?;
                Ok(Step::Then(After::Nothing, vec![place.c_host()]))
            }
            libc::SYS_renameat | libc::SYS_renameat2 => {
                let old = self.place(thread, a[0], &text(a[1])?, false)?;
                let new = self.place(thread, a[2], &text(a[3])?, false)?;
                let tree = &self.state(thread)?.tree;
                if tree.is_mount(&old.guest) || tree.is_mount(&new.guest) {
                    return Err(libc::EBUSY);
                }
                if old.exists {
                    self.permit_change(thread, &old)?;
                    self.permit_change(thread, &new)?;
                }
                self.put(regs, 1, &old, scratch)?;
                self.put(regs, 3, &new, scratch)?;
                Ok(Step::Then(After::Nothing, vec![old.c_host(), new.c_host()]))
            }
            libc::SYS_linkat => {
                let path = text(a[1])?;
                let old = if path.is_empty() && may_be_empty(a[4]) {
                    self.file(thread, a[0])
                } else {
                    let follow = a[4] as i32 & libc::AT_SYMLINK_FOLLOW != 0;
                    let place = self.place(thread, a[0], &path, follow)?;
                    self.put(regs, 1, &place, scratch)?;
                    place.c_host()
                };
                let new = self.place(thread, a[2], &text(a[3])?, false)?;
                if !new.exists {
                    self.permit_change(thread, &new)?;
                }
                self.put(regs, 3, &new, scratch)?;
                Ok(Step::Then(After::Link(old, new.c_host()), vec![new.c_host()]))
            }
            libc::SYS_symlinkat => {
                let place = self.place(thread, a[1], &text(a[2])?, false)?;
                if !place.exists {
                    self.permit_change(thread, &place)?;
                }
                self.put(regs, 2, &place, scratch)?;
                Ok(Step::Then(After::Nothing, vec![place.c_host()]))
            }
            libc::SYS_fchmodat | FCHMODAT2 => {
                let flags = if call == FCHMODAT2 { a[3] } else { 0 };
                let path = text(a[1])?;
                if path.is_empty() {
                    return Ok(Step::Go);
                }
                let place = self.place(thread, a[0], &path, followed(flags))?;
                if place.exists {
                    self.permit_owner(thread, &place.c_host())?;
                }
                self.put(regs, 1, &place, scratch)?;
                Ok(Step::Then(if root { After::Pretend } else { After::Nothing }, vec![]))
            }
            libc::SYS_fchownat => {
                let asked = self.asked(thread, a[0], a[1], a[4])?;
                self.give(thread, &asked.path, asked.follow, a[2] as u32, a[3] as u32)
            }
            libc::SYS_fchown => self.give(thread, &self.file(thread, a[0]), true, a[1] as u32, a[2] as u32),
            libc::SYS_utimensat if a[1] == 0 => Ok(Step::Go),
            libc::SYS_utimensat => {
                let path = text(a[1])?;
                if path.is_empty() {
                    return Ok(Step::Go);
                }
                let place = self.place(thread, a[0], &path, followed(a[3]))?;
                if place.exists {
                    // The current time can be set by everybody who could have written something.
                    let host = place.c_host();
                    let written = a[2] == 0 && self.permit(thread, &host, libc::W_OK).is_ok();
                    if !written {
                        self.permit_owner(thread, &host)?;
                    }
                }
                self.put(regs, 1, &place, scratch)?;
                Ok(Step::Then(After::Nothing, vec![]))
            }
            libc::SYS_setxattr | libc::SYS_lsetxattr | libc::SYS_fsetxattr => {
                let name = sys::read_text(thread, a[1], 256)?;
                let is_special = [&b"security."[..], b"trusted.", b"system."].iter().any(|s| name.starts_with(s));
                if root && is_special {
                    return Ok(Step::Done(0));
                }
                if call == libc::SYS_fsetxattr {
                    return Ok(Step::Go);
                }
                self.attribute(thread, regs, call == libc::SYS_setxattr, scratch)
            }
            libc::SYS_getxattr | libc::SYS_listxattr | libc::SYS_removexattr => {
                self.attribute(thread, regs, true, scratch)
            }
            libc::SYS_lgetxattr | libc::SYS_llistxattr | libc::SYS_lremovexattr => {
                self.attribute(thread, regs, false, scratch)
            }
            libc::SYS_bind | libc::SYS_connect => self.socket(thread, regs, call == libc::SYS_bind, scratch),
            libc::SYS_getsockname | libc::SYS_getpeername => {
                let room = number(thread, a[2])? as usize;
                Ok(Step::Then(After::Name { at: a[1], length_at: a[2], room }, vec![]))
            }
            libc::SYS_getsockopt => Ok(Step::Then(After::Peer(a[3]), vec![])),
            libc::SYS_sendmsg => self.introduce(thread, regs, scratch),
            libc::SYS_prctl => match a[0] as i32 {
                // Otherwise the process could not be looked into any more.
                libc::PR_SET_DUMPABLE => {
                    if let Some(program) = state.loading.take() {
                        self.fail(thread, &program.path, a[1] as Errno);
                    }
                    Ok(Step::Done(0))
                }
                libc::PR_SET_KEEPCAPS => {
                    state.user.keeps = a[1] != 0;
                    Ok(Step::Done(0))
                }
                _ if powerful => Ok(Step::Done(0)),
                _ => Ok(Step::Go),
            },
            libc::SYS_getresuid | libc::SYS_getresgid => {
                let user = &self.state(thread)?.user;
                let ids = if call == libc::SYS_getresuid { user.user } else { user.group };
                for (at, id) in a.iter().zip([ids.real, ids.effective, ids.saved]) {
                    sys::write(thread, *at, &id.to_le_bytes())?;
                }
                Ok(Step::Done(0))
            }
            libc::SYS_getgroups => {
                let groups = &self.state(thread)?.user.groups;
                let room = a[0] as i32;
                if room != 0 {
                    if i64::from(room) < groups.len() as i64 {
                        return Err(libc::EINVAL);
                    }
                    sys::write(thread, a[1], &numbers(groups))?;
                }
                Ok(Step::Done(groups.len() as i64))
            }
            libc::SYS_setgroups => {
                if !powerful {
                    return Err(libc::EPERM);
                }
                let count = usize::try_from(a[0] as i32).ok().filter(|n| *n <= 65536).ok_or(libc::EINVAL)?;
                let bytes = sys::read(thread, a[1], count * 4)?;
                let groups = bytes.as_chunks::<4>().0.iter().map(|g| u32::from_le_bytes(*g)).collect();
                self.threads.get_mut(&thread).ok_or(libc::ESRCH)?.user.groups = groups;
                Ok(Step::Done(0))
            }
            libc::SYS_capget => {
                /// The version with two times 32 capabilities.
                const THIRD: u32 = 0x2008_0522;
                if number(thread, a[0])? != THIRD {
                    sys::write(thread, a[0], &THIRD.to_le_bytes())?;
                    return if a[1] == 0 { Ok(Step::Done(0)) } else { Err(libc::EINVAL) };
                }
                if a[1] != 0 {
                    // Effective and permitted, but nothing to pass on. There are 41 of them.
                    let all = if root { [u32::MAX, u32::MAX, 0, 0x1ff, 0x1ff, 0] } else { [0; 6] };
                    sys::write(thread, a[1], &numbers(&all))?;
                }
                Ok(Step::Done(0))
            }
            libc::SYS_chroot => {
                let place = self.place(thread, here, &text(a[0])?, true)?;
                if !powerful {
                    return Err(libc::EPERM);
                }
                if !sys::stat(&place.c_host(), true)?.is_folder() {
                    return Err(libc::ENOTDIR);
                }
                let Thread { process, tree, .. } = self.state(thread)?;
                let (process, tree) = (*process, Rc::new(tree.from(&place.guest)));
                // The threads of a process have this in common.
                for state in self.threads.values_mut().filter(|t| t.process == process) {
                    state.tree = tree.clone();
                }
                Ok(Step::Done(0))
            }
            libc::SYS_uname => {
                /// Six texts of this length, and the second one is the name of the computer.
                const TEXT: usize = 65;
                let mut names = [0u8; 6 * TEXT];
                sys::check(unsafe { libc::syscall(libc::SYS_uname, names.as_mut_ptr()) } as i64)?;
                let name = &self.state(thread)?.tree.name;
                if !name.is_empty() {
                    let name = &name[..name.len().min(TEXT - 1)];
                    names[TEXT..2 * TEXT].fill(0);
                    names[TEXT..TEXT + name.len()].copy_from_slice(name);
                }
                sys::write(thread, a[0], &names)?;
                Ok(Step::Done(0))
            }
            libc::SYS_sched_getaffinity | libc::SYS_sched_setaffinity => {
                let whom = if a[0] == 0 { thread } else { a[0] as i32 };
                let room = (a[1] as usize).min(128);
                if call == libc::SYS_sched_setaffinity {
                    let cpus = sys::read(thread, a[2], room)?;
                    self.pace.choose(whom, &cpus);
                    return Ok(Step::Go);
                }
                match self.pace.cpus(whom) {
                    Some(_) => Ok(Step::Then(After::Cpus { at: a[2], room }, vec![])),
                    None => Ok(Step::Go),
                }
            }
            OPENAT2 | IO_URING_SETUP | LANDLOCK_CREATE_RULESET => Err(libc::ENOSYS),
            libc::SYS_socket => Err(libc::EPROTONOSUPPORT),
            libc::SYS_name_to_handle_at => Err(libc::EOPNOTSUPP),
            _ => Ok(Step::Go),
        }
    }

    fn attribute(&self, thread: i32, regs: &mut Regs, follow: bool, scratch: &mut Scratch) -> Result<Step, Errno> {
        let path = sys::read_text(thread, regs.x[0], PATH_MAX)?;
        let place = self.place(thread, libc::AT_FDCWD as u64, &path, follow)?;
        self.put(regs, 0, &place, scratch)?;
        Ok(Step::Then(After::Nothing, vec![]))
    }

    /// Somebody may say in a message who they are. The kernel checks that, and knows only the user of the app.
    fn introduce(&self, thread: i32, regs: &mut Regs, scratch: &mut Scratch) -> Result<Step, Errno> {
        /// What comes before each piece of what goes along with a message: its length, the level and the kind.
        const HEAD: usize = 16;
        let mut message = sys::read(thread, regs.x[1], size_of::<libc::msghdr>())?;
        let long = |bytes: &[u8], at: usize| u64::from_le_bytes(bytes[at..at + 8].try_into().unwrap());
        let short = |bytes: &[u8], at: usize| u32::from_le_bytes(bytes[at..at + 4].try_into().unwrap());
        let (along, length) = (long(&message, 32), long(&message, 40) as usize);
        if along == 0 || !(HEAD..=PATH_MAX).contains(&length) {
            return Ok(Step::Go);
        }
        let mut all = sys::read(thread, along, length)?;
        let (mut at, mut found) = (0, false);
        while at + HEAD <= length {
            let size = long(&all, at) as usize;
            if size < HEAD || size > length - at {
                break;
            }
            let kind = (short(&all, at + 8) as i32, short(&all, at + 12) as i32);
            // The process, the user and the group.
            if kind == (libc::SOL_SOCKET, libc::SCM_CREDENTIALS) && size >= HEAD + 12 {
                let User { user, group, .. } = &self.state(thread)?.user;
                let is_one = |ids: &Ids, id| [ids.real, ids.effective, ids.saved].contains(&id);
                let (at, may) = (at + HEAD + 4, self.state(thread)?.user.is_powerful());
                if !may && !(is_one(user, short(&all, at)) && is_one(group, short(&all, at + 4))) {
                    return Err(libc::EPERM);
                }
                all[at..at + 8].copy_from_slice(&numbers(&[self.me.0, self.me.1]));
                found = true;
            }
            at += size.next_multiple_of(8);
        }
        if !found {
            return Ok(Step::Go);
        }
        message[32..40].copy_from_slice(&scratch.put(&all)?.to_le_bytes());
        regs.x[1] = scratch.put(&message)?;
        Ok(Step::Then(After::Nothing, vec![]))
    }

    /// `chown`
    fn give(&self, thread: i32, path: &CString, follow: bool, user: u32, group: u32) -> Result<Step, Errno> {
        const SAME: u32 = u32::MAX;
        let (stat, mine) = self.look(thread, path, follow)?;
        let who = &self.state(thread)?.user;
        let own = who.user.effective == stat.user
            && (user == SAME || user == stat.user)
            && (group == SAME || group == who.group.effective || who.groups.contains(&group));
        if !who.is_powerful() && !own {
            return Err(libc::EPERM);
        }
        if mine {
            let new = |id, old| if id == SAME { old } else { id };
            sys::set_owner(path, follow, new(user, stat.user), new(group, stat.group));
        }
        Ok(Step::Done(0))
    }

    /// `execve`
    fn start(&mut self, thread: i32, regs: &mut Regs, at: [usize; 2], scratch: &mut Scratch) -> Result<Step, Errno> {
        let given = sys::read_text(thread, regs.x[at[0]], PATH_MAX)?;
        let (folder, flags) = if at[0] == 1 { (regs.x[0], regs.x[4]) } else { (libc::AT_FDCWD as u64, 0) };
        let Thread { tree, user, .. } = self.state(thread)?;
        let (tree, user) = (tree.clone(), user.clone());
        let place = if given.is_empty() && may_be_empty(flags) {
            // A program that is only known as an open file.
            let file = self.file(thread, folder);
            let host = sys::readlink(&file).map_err(|_| libc::EBADF)?;
            let guest = tree.guest(&host).unwrap_or(host);
            Place { guest, host: file.into_bytes(), exists: true, plain: false }
        } else {
            self.place(thread, folder, &given, followed(flags))?
        };
        let given = if given.is_empty() { place.guest.clone() } else { given };
        let mut launch = Launch { tree, user, place, given, words: None, env: None, folder: None };
        if launch.place.host == self.helper.as_bytes() {
            let texts = |at| -> Result<Vec<Vec<u8>>, Errno> {
                list(thread, at)?.into_iter().map(|word| sys::read_text(thread, word, TEXT_MAX)).collect()
            };
            let (words, env) = (texts(regs.x[at[1]])?, texts(regs.x[at[1] + 1])?);
            launch = self.elsewhere(thread, &words, env)?;
        }
        self.run_instead(thread, regs, at, scratch, launch)
    }

    /// `on SPACE [COMMAND]`: the rest of the words is a command for another space. The program does not come back from
    /// there, but keeps its terminal, its files and its place among the processes.
    fn elsewhere(&self, thread: i32, words: &[Vec<u8>], env: Vec<Vec<u8>>) -> Result<Launch, Errno> {
        // Only the helper itself can explain anything, and it needs the device around it for that.
        let say = |code: i32, text: String| -> Result<Launch, Errno> {
            let device = (self.spaces)(crate::space::ANDROID, None).map_err(|_| libc::ENOENT)?;
            let host = self.helper.to_bytes().to_vec();
            let place = Place { guest: host.clone(), host: host.clone(), exists: true, plain: false };
            let words = vec![host.clone(), b"say".to_vec(), code.to_string().into_bytes(), text.into_bytes()];
            let (words, env) = (Some(words), Some(device.env));
            Ok(Launch { tree: device.tree, place, given: host, words, env, folder: None, user: device.user })
        };
        let mut words = words.iter().skip(1);
        let (mut name, mut user) = (words.next(), None);
        if name.is_some_and(|n| n == b"-u") {
            (user, name) = (words.next(), words.next());
        }
        let text = |text: &Vec<u8>| String::from_utf8_lossy(text).into_owned();
        let name = name.map(text).unwrap_or_default();
        let entry = match (self.spaces)(&name, user.map(text).as_deref()) {
            Ok(entry) => entry,
            Err(e) => return say(if name.is_empty() { 0 } else { 125 }, format!("{e:#}")),
        };
        // The way there may be written as for other programs of this kind.
        let words: Vec<Vec<u8>> = words.skip_while(|w| *w == b"--").cloned().collect();
        let words = entry.command(&words);
        let env = entry.env_after(env);
        let host = sys::readlink(&self.file(thread, libc::AT_FDCWD as u64))?;
        let (base, folder) = match entry.tree.guest(&host) {
            Some(base) => (base, None),
            None => {
                let home = entry.tree.find(&entry.folder, true).or_else(|_| entry.tree.find(b"/", true))?;
                (home.guest, Some(home.host))
            }
        };
        let Some(given) = search(&entry.tree, &words[0], &env) else {
            return say(127, format!("There is no program '{}' in {name}.", text(&words[0])));
        };
        let place = self.find(&entry.tree, thread, &base, &given, true)?;
        // Another door is behind this one, unless the helper itself is what has to run there.
        if place.host == self.helper.as_bytes() && entry.front.is_empty() {
            return self.elsewhere(thread, &words, env);
        }
        Ok(Launch { tree: entry.tree, user: entry.user, place, given, words: Some(words), env: Some(env), folder })
    }

    /// Finds out what really has to run, and asks the kernel for the helper instead.
    fn run_instead(
        &mut self,
        thread: i32,
        regs: &mut Regs,
        at: [usize; 2],
        scratch: &mut Scratch,
        launch: Launch,
    ) -> Result<Step, Errno> {
        let Launch { tree, mut user, mut place, given, words, env, folder } = launch;
        let name = given.rsplit(|b| *b == b'/').next().unwrap_or_default().to_vec();
        let mut called = given;
        let mut front: Vec<Vec<u8>> = Vec::new();
        let mut found = None;
        // A script can name another one, but not without end.
        for _ in 0..5 {
            let (stat, mine) = self.look_as(&tree, &user, &place.c_host(), true)?;
            let runs = is(&stat, libc::S_IFREG)
                && if mine { user.may(stat.mode, stat.user, stat.group, 1, true) } else { stat.mode & 0o111 != 0 };
            if !runs {
                return Err(libc::EACCES);
            }
            let file = open(&place, &stat, mine)?;
            match elf::read(&file)? {
                Start::Program(elf) => {
                    found = Some((Part { file, elf }, stat, mine));
                    break;
                }
                Start::Script { interpreter, argument } => {
                    let words = [interpreter.clone()].into_iter().chain(argument).chain([called]);
                    front = words.chain(front.into_iter().skip(1)).collect();
                    place = self.find(&tree, thread, b"/", &interpreter, true)?;
                    called = interpreter;
                }
            }
        }
        let (main, stat, mine) = found.ok_or(libc::ELOOP)?;
        if main.elf.machine != elf::ARM64 {
            return Err(libc::ENOEXEC);
        }
        let loader = match &main.elf.interpreter {
            None => None,
            Some(path) => {
                let place = self.find(&tree, thread, b"/", path, true)?;
                let (stat, mine) = self.look_as(&tree, &user, &place.c_host(), true)?;
                let file = open(&place, &stat, mine)?;
                match elf::read(&file)? {
                    Start::Program(elf) if elf.machine == elf::ARM64 => Some(Part { file, elf }),
                    _ => return Err(libc::ELIBBAD),
                }
            }
        };
        let before = (user.user.effective, user.group.effective);
        // Programs such as sudo run as whom they belong to. That works for files of the space only.
        if mine && stat.mode & libc::S_ISUID != 0 {
            user.user = Ids { real: user.user.real, ..Ids::all(stat.user) };
        }
        if mine && stat.mode & 0o2010 == 0o2010 {
            user.group = Ids { real: user.group.real, ..Ids::all(stat.group) };
        }
        user.user = Ids { saved: user.user.effective, files: user.user.effective, ..user.user };
        user.group = Ids { saved: user.group.effective, files: user.group.effective, ..user.group };
        user.renew();
        let elevated = before != (user.user.effective, user.group.effective);

        let mut put = |texts: &[Vec<u8>], rest: Vec<u64>| -> Result<u64, Errno> {
            let mut all = Vec::new();
            for text in texts {
                all.push(scratch.text(text)?.to_le_bytes());
            }
            all.extend(rest.iter().map(|w| w.to_le_bytes()));
            all.push([0; 8]);
            scratch.put(&all.concat())
        };
        if words.is_some() || !front.is_empty() {
            let rest = if words.is_some() { Vec::new() } else { list(thread, regs.x[at[1]])? };
            // As the kernel would do it: the interpreter and the script take the place of the first argument.
            let skip = usize::from(!front.is_empty());
            front.extend(words.into_iter().flatten().skip(skip));
            regs.x[at[1]] = put(&front, rest.into_iter().skip(skip).collect())?;
        }
        if let Some(env) = env {
            regs.x[at[1] + 1] = put(&env, Vec::new())?;
        }
        regs.x[at[0]] = scratch.text(self.helper.as_bytes())?;
        if at[0] == 1 {
            (regs.x[0], regs.x[4]) = (libc::AT_FDCWD as u64, 0);
        }
        let program = Program { main, loader, path: place.guest, name, user, tree, folder, elevated };
        self.threads.get_mut(&thread).ok_or(libc::ESRCH)?.start = Some(Box::new(program));
        Ok(Step::Then(After::Start, vec![]))
    }

    /// `bind` and `connect`
    fn socket(&mut self, thread: i32, regs: &mut Regs, own: bool, scratch: &mut Scratch) -> Result<Step, Errno> {
        let length = regs.x[2] as u32 as usize;
        if !(3..=128).contains(&length) {
            return Ok(Step::Go);
        }
        let mut address = sys::read(thread, regs.x[1], length)?;
        match i32::from(u16::from_le_bytes([address[0], address[1]])) {
            libc::AF_UNIX => {
                let name = socket_name(&address);
                // Those without a file are the same everywhere.
                if name.is_empty() {
                    return Ok(Step::Go);
                }
                let place = self.place(thread, libc::AT_FDCWD as u64, name, !own)?;
                if place.plain {
                    return Ok(Step::Go);
                }
                let (host, folder) = if place.host.len() < SOCKET_NAME {
                    (place.host.clone(), None)
                } else {
                    let (host, folder) = self.shorter(&place.host)?;
                    (host, Some(folder))
                };
                if host.len() >= SOCKET_NAME {
                    return Err(libc::ENAMETOOLONG);
                }
                let owned = own && self.state(thread)?.user.user.files != 0;
                let after = if owned {
                    After::Owner(place.c_host())
                } else {
                    After::Socket { _folder: folder }
                };
                address.truncate(2);
                address.extend(&host);
                address.push(0);
                self.sockets.insert(host, place.guest.clone());
                regs.x[1] = scratch.put(&address)?;
                regs.x[2] = address.len() as u64;
                Ok(Step::Then(after, if own { vec![place.c_host()] } else { vec![] }))
            }
            libc::AF_INET | libc::AF_INET6 if length >= 8 => {
                let port = u16::from_be_bytes([address[2], address[3]]);
                let instead = if own {
                    if port == 0 || port >= self.first_free_port || !self.state(thread)?.user.is_root() {
                        return Ok(Step::Go);
                    }
                    let instead = port + PORT_SHIFT;
                    if self.ports.insert(port, instead).is_none() {
                        eprint!("emupilot: Android keeps port {port} for itself. This is port {instead} instead.\r\n");
                    }
                    instead
                } else {
                    match self.ports.get(&port) {
                        Some(instead) if is_here(&address) => *instead,
                        _ => return Ok(Step::Go),
                    }
                };
                address[2..4].copy_from_slice(&instead.to_be_bytes());
                regs.x[1] = scratch.put(&address)?;
                Ok(Step::Then(After::Nothing, vec![]))
            }
            _ => Ok(Step::Go),
        }
    }

    /// Another way to write a path that is too long for a socket: through a folder that is open here.
    fn shorter(&mut self, host: &[u8]) -> Result<(Vec<u8>, Fd), Errno> {
        let split = host.iter().rposition(|b| *b == b'/').ok_or(libc::EINVAL)?;
        let flags = libc::O_PATH | libc::O_DIRECTORY | libc::O_CLOEXEC;
        let folder = Fd(sys::check(unsafe { libc::open(sys::c(&host[..split]).as_ptr(), flags) })? as i32);
        // A new number each time keeps names apart that programs ask for later.
        self.next_file = if self.next_file >= 9000 { 500 } else { self.next_file + 1 };
        let folder = match sys::check(unsafe { libc::fcntl(folder.0, libc::F_DUPFD_CLOEXEC, self.next_file) }) {
            Ok(file) => Fd(file as i32),
            Err(_) => folder,
        };
        let name = [format!("/proc/{}/fd/{}", std::process::id(), folder.0).as_bytes(), &host[split..]].concat();
        Ok((name, folder))
    }

    /// Opens up files of the space for root, which modes do not stop.
    fn pry(&self, paths: &[CString]) -> Vec<(CString, u32)> {
        let mut opened = Vec::new();
        for path in paths {
            let bytes = path.as_bytes();
            let end = bytes.iter().rposition(|b| *b != b'/').map_or(0, |at| at + 1);
            let parent = bytes[..end].iter().rposition(|b| *b == b'/').unwrap_or(0);
            for path in [sys::c(&bytes[..parent]), sys::c(&bytes[..end])] {
                let Ok(stat) = sys::stat(&path, false) else { continue };
                let need = match stat.kind() {
                    kind if kind == libc::S_IFDIR => 0o700,
                    kind if kind == libc::S_IFREG => 0o600,
                    _ => continue,
                };
                let mode = stat.mode & 0o7777;
                if stat.user == self.me.0 && mode & need != need && sys::chmod(&path, mode | need).is_ok() {
                    opened.push((path, mode));
                }
            }
        }
        opened
    }

    /// Finishes a system call that was changed. `None` lets the thread make it again.
    pub(crate) fn leave(&mut self, thread: i32, pending: Pending, result: i64) -> Option<i64> {
        let (denied, forbidden) = (-i64::from(libc::EACCES), -i64::from(libc::EPERM));
        let state = self.threads.get(&thread)?;
        if result == denied && state.user.is_root() && !state.tried && !pending.paths.is_empty() {
            let opened = self.pry(&pending.paths);
            if !opened.is_empty() {
                let state = self.threads.get_mut(&thread)?;
                (state.pried, state.tried) = (opened, true);
                return None;
            }
        }
        let state = self.threads.get_mut(&thread)?;
        state.tried = false;
        for (path, mode) in state.pried.drain(..) {
            let _ = sys::chmod(&path, mode);
        }
        let ids = (state.user.user.files, state.user.group.files);
        match pending.after {
            After::Start => state.start = None,
            After::Owner(path) if result >= 0 => sys::set_owner(&path, false, ids.0, ids.1),
            After::Pretend if result == forbidden => return Some(0),
            After::Link(old, new) if result == denied || result == forbidden => {
                let failed = |e: std::io::Error| -i64::from(e.raw_os_error().unwrap_or(libc::EIO));
                return Some(sys::copy(&old, &new).map_or_else(failed, |()| 0));
            }
            After::Name { at, length_at, room } if result == 0 => {
                let _ = self.name(thread, at, length_at, room);
            }
            After::Cpus { at, room } if result > 0 => {
                if let Some(cpus) = self.pace.cpus(thread) {
                    let cpus = cpus.map(u64::to_le_bytes).concat();
                    let _ = sys::write(thread, at, &cpus[..room.min(result as usize)]);
                }
            }
            After::Peer(at) if result == 0 => {
                let _ = self.peer(thread, at);
            }
            _ => {}
        }
        Some(result)
    }

    /// Writes the name of a socket as the space knows it over the one the kernel gave.
    fn name(&self, thread: i32, at: u64, length_at: u64, room: usize) -> Result<(), Errno> {
        let length = number(thread, length_at)? as usize;
        let mut address = sys::read(thread, at, length.min(room).min(128))?;
        if address.len() < 4 {
            return Ok(());
        }
        match i32::from(u16::from_le_bytes([address[0], address[1]])) {
            libc::AF_UNIX if address[2] != 0 => {
                let name = socket_name(&address);
                let tree = &self.state(thread)?.tree;
                let Some(guest) = self.sockets.get(name).cloned().or_else(|| tree.guest(name)) else {
                    return Ok(());
                };
                address.truncate(2);
                address.extend(guest);
                address.push(0);
                sys::write(thread, length_at, &(address.len() as u32).to_le_bytes())?;
                address.truncate(room);
            }
            libc::AF_INET | libc::AF_INET6 => {
                let port = u16::from_be_bytes([address[2], address[3]]);
                let Some((real, _)) = self.ports.iter().find(|(_, instead)| **instead == port) else { return Ok(()) };
                address[2..4].copy_from_slice(&real.to_be_bytes());
            }
            _ => return Ok(()),
        }
        sys::write(thread, at, &address)
    }

    /// Services ask the kernel who their clients are, and would hear of the app instead of the user in the space.
    fn peer(&self, thread: i32, at: u64) -> Result<(), Errno> {
        let (process, user) = (number(thread, at)? as i32, number(thread, at + 4)?);
        if user != self.me.0 {
            return Ok(());
        }
        let user = self.threads.get(&process).map(|t| (t.user.user.effective, t.user.group.effective));
        let (user, group) = user.unwrap_or((0, 0));
        sys::write(thread, at + 4, &numbers(&[user, group]))
    }
}
