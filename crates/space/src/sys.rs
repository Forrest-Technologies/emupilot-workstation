//! The few calls of the kernel this needs that the standard library does not have, and the memory of other processes.

use std::{
    ffi::{CStr, CString},
    os::{fd::RawFd, unix::ffi::OsStrExt},
    path::Path,
};

pub type Errno = i32;

// The library has no names for these on Android.
pub const AT_EACCESS: i32 = 0x200;
pub const ITIMER_REAL: i32 = 0;
pub const TIOCSPTLCK: u32 = 0x4004_5431;
pub const TIOCGPTN: u32 = 0x8004_5430;
pub const TIOCGSID: u32 = 0x5429;

pub fn errno() -> Errno {
    std::io::Error::last_os_error().raw_os_error().unwrap_or(libc::EIO)
}

pub fn check(result: impl Into<i64>) -> Result<i64, Errno> {
    let result = result.into();
    if result == -1 { Err(errno()) } else { Ok(result) }
}

/// Text for the kernel. What it asks about never has a zero inside, and neither do paths that came from it.
pub fn c(text: impl Into<Vec<u8>>) -> CString {
    let mut text = text.into();
    text.truncate(text.iter().position(|b| *b == 0).unwrap_or(text.len()));
    CString::new(text).unwrap_or_default()
}

/// The version of the kernel, as it says itself.
pub fn kernel() -> String {
    let mut name: libc::utsname = unsafe { std::mem::zeroed() };
    unsafe { libc::uname(&mut name) };
    unsafe { CStr::from_ptr(name.release.as_ptr()) }.to_string_lossy().into_owned()
}

pub fn readlink(path: &CStr) -> Result<Vec<u8>, Errno> {
    let mut target = [0u8; libc::PATH_MAX as usize];
    // The kernel writes no more than it is told to.
    let length = unsafe { libc::readlink(path.as_ptr(), target.as_mut_ptr().cast(), target.len()) };
    Ok(target[..check(length as i64)? as usize].to_vec())
}

/// `struct stat` of the kernel for 64 bits, up to where this looks.
#[repr(C)]
#[derive(Clone, Copy, Default, Debug)]
pub struct Stat {
    pub device: u64,
    pub file: u64,
    pub mode: u32,
    pub links: u32,
    pub user: u32,
    pub group: u32,
    pub rest: [u64; 12],
}

impl Stat {
    pub fn kind(&self) -> u32 {
        self.mode & libc::S_IFMT
    }

    pub fn is_folder(&self) -> bool {
        self.kind() == libc::S_IFDIR
    }
}

pub fn stat(path: &CStr, follow: bool) -> Result<Stat, Errno> {
    let mut stat = Stat::default();
    let flags = if follow { 0 } else { libc::AT_SYMLINK_NOFOLLOW };
    let at = &raw mut stat;
    check(unsafe { libc::syscall(libc::SYS_newfstatat, libc::AT_FDCWD, path.as_ptr(), at, flags) } as i64)?;
    Ok(stat)
}

pub fn can(path: &CStr, how: i32) -> bool {
    unsafe { libc::access(path.as_ptr(), how) == 0 }
}

pub fn chmod(path: &CStr, mode: u32) -> Result<(), Errno> {
    check(unsafe { libc::chmod(path.as_ptr(), mode as libc::mode_t) }).map(drop)
}

/// Where the owner of a file is kept, because on the device everything belongs to the app.
const OWNER: &CStr = c"user.emupilot.owner";

/// Does something that needs `bits` of the mode of a file, which its owner may not have. They are only there for as long
/// as it takes.
fn with(path: &CStr, bits: u32, act: impl Fn() -> i64) -> i64 {
    let result = act();
    if result != -1 || errno() != libc::EACCES {
        return result;
    }
    let Ok(Stat { mode, .. }) = stat(path, true) else { return -1 };
    if mode & bits == bits || chmod(path, mode & 0o7777 | bits).is_err() {
        return -1;
    }
    let result = act();
    let _ = chmod(path, mode & 0o7777);
    result
}

/// User and group that a file was given in the space.
pub fn owner(path: &CStr, follow: bool) -> Option<(u32, u32)> {
    let text = std::cell::RefCell::new([0u8; 24]);
    let get = if follow { libc::getxattr } else { libc::lgetxattr };
    let length = with(path, 0o400, || {
        let mut text = text.borrow_mut();
        unsafe { get(path.as_ptr(), OWNER.as_ptr(), text.as_mut_ptr().cast(), text.len()) as i64 }
    });
    let text = text.into_inner();
    let text = std::str::from_utf8(text.get(..usize::try_from(length).ok()?)?).ok()?;
    let (user, group) = text.split_once(':')?;
    Some((user.parse().ok()?, group.parse().ok()?))
}

/// Remembers whose file it is. Links cannot carry this, and neither can some file systems.
pub fn set_owner(path: &CStr, follow: bool, user: u32, group: u32) {
    let text = format!("{user}:{group}");
    with(path, 0o200, || unsafe {
        if (user, group) == (0, 0) {
            let remove = if follow { libc::removexattr } else { libc::lremovexattr };
            remove(path.as_ptr(), OWNER.as_ptr()).into()
        } else {
            let set = if follow { libc::setxattr } else { libc::lsetxattr };
            set(path.as_ptr(), OWNER.as_ptr(), text.as_ptr().cast(), text.len(), 0).into()
        }
    });
}

/// Copies a file with all that belongs to it to a name that is still free.
pub fn copy(from: &CStr, to: &CStr) -> std::io::Result<()> {
    use std::os::unix::{
        ffi::OsStrExt,
        fs::{MetadataExt, OpenOptionsExt, PermissionsExt, symlink},
    };
    let path = |c: &CStr| std::path::PathBuf::from(std::ffi::OsStr::from_bytes(c.to_bytes()));
    let (old, new) = (path(from), path(to));
    // Links in /proc stand for files without a name, so what they lead to is meant.
    let meta = if from.to_bytes().starts_with(b"/proc/") { old.metadata()? } else { old.symlink_metadata()? };
    if meta.is_symlink() {
        return symlink(old.read_link()?, new);
    }
    let mut source = std::fs::File::open(&old)?;
    let mut target = std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(&new)?;
    std::io::copy(&mut source, &mut target)?;
    target.set_permissions(std::fs::Permissions::from_mode(meta.mode() & 0o7777))?;
    if let Ok(time) = meta.modified() {
        let _ = target.set_modified(time);
    }
    if let Some((user, group)) = owner(from, true) {
        set_owner(to, false, user, group);
    }
    Ok(())
}

/// Lets everybody in a space open a file or folder that was made for it. Android starts apps in a way that keeps
/// everything new to themselves, and the users of a space are as strict with each other as those of a computer.
pub fn open_to_all(path: &Path) -> std::io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let meta = path.metadata()?;
    let mode = if meta.is_dir() { 0o755 } else { 0o644 };
    if meta.permissions().mode() & 0o7777 == mode {
        return Ok(());
    }
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode))
}

/// How many bytes are free where a file or folder is, and how many there are.
pub fn room(path: &Path) -> std::io::Result<(u64, u64)> {
    let mut all: libc::statvfs = unsafe { std::mem::zeroed() };
    check(unsafe { libc::statvfs(c(path.as_os_str().as_bytes()).as_ptr(), &mut all) })
        .map_err(std::io::Error::from_raw_os_error)?;
    #[allow(clippy::unnecessary_cast)]
    let size = all.f_frsize as u64;
    #[allow(clippy::unnecessary_cast)]
    Ok((all.f_bavail as u64 * size, all.f_blocks as u64 * size))
}

/// Refuses to write that many bytes there when too little would be left. Without any room, not even Android itself could
/// save its settings.
pub fn check_room(path: &Path, more: u64) -> std::io::Result<()> {
    const LEAST: u64 = 200 << 20;
    if room(path)?.0 >= LEAST.saturating_add(more) {
        return Ok(());
    }
    Err(std::io::Error::new(std::io::ErrorKind::StorageFull, "There is not enough room left on this device."))
}

/// An address without the mark that Android puts into the highest byte of some, which only the processor ignores.
fn unmarked(address: u64) -> u64 {
    address & ((1 << 56) - 1)
}

/// The memory of a process as a file, for kernels that were built without the calls for it.
fn memory(process: i32, how: i32) -> Result<Fd, Errno> {
    let path = c(format!("/proc/{process}/mem"));
    check(unsafe { libc::open(path.as_ptr(), how | libc::O_CLOEXEC) }).map(|file| Fd(file as RawFd))
}

fn read_file_of(process: i32, from: u64, to: &mut [u8]) -> Result<usize, Errno> {
    let file = memory(process, libc::O_RDONLY)?;
    let n = unsafe { libc::pread64(file.0, to.as_mut_ptr().cast(), to.len(), from as i64) };
    // The file says EIO, or nothing at all, where the calls say EFAULT.
    if n > 0 { Ok(n as usize) } else { Err(libc::EFAULT) }
}

fn write_file_of(process: i32, to: u64, data: &[u8]) -> Result<usize, Errno> {
    let file = memory(process, libc::O_WRONLY)?;
    let n = unsafe { libc::pwrite64(file.0, data.as_ptr().cast(), data.len(), to as i64) };
    if n > 0 { Ok(n as usize) } else { Err(libc::EFAULT) }
}

pub fn read_into(process: i32, from: u64, to: &mut [u8]) -> Result<usize, Errno> {
    let from = unmarked(from);
    let local = libc::iovec { iov_base: to.as_mut_ptr().cast(), iov_len: to.len() };
    let remote = libc::iovec { iov_base: from as *mut _, iov_len: to.len() };
    let n = unsafe { libc::process_vm_readv(process, &local, 1, &remote, 1, 0) };
    if n == -1 && errno() == libc::ENOSYS {
        return read_file_of(process, from, to);
    }
    check(n as i64).map(|n| n as usize)
}

pub fn read(process: i32, from: u64, length: usize) -> Result<Vec<u8>, Errno> {
    let mut data = vec![0; length];
    if length > 0 && read_into(process, from, &mut data)? != length {
        return Err(libc::EFAULT);
    }
    Ok(data)
}

pub fn write(process: i32, to: u64, data: &[u8]) -> Result<(), Errno> {
    if data.is_empty() {
        return Ok(());
    }
    let to = unmarked(to);
    let local = libc::iovec { iov_base: data.as_ptr().cast_mut().cast(), iov_len: data.len() };
    let remote = libc::iovec { iov_base: to as *mut _, iov_len: data.len() };
    let n = unsafe { libc::process_vm_writev(process, &local, 1, &remote, 1, 0) };
    let n = if n == -1 && errno() == libc::ENOSYS {
        write_file_of(process, to, data)?
    } else {
        check(n as i64)? as usize
    };
    if n == data.len() { Ok(()) } else { Err(libc::EFAULT) }
}

/// Text that ends with a zero, of at most `limit` bytes.
pub fn read_text(process: i32, mut from: u64, limit: usize) -> Result<Vec<u8>, Errno> {
    if from == 0 {
        return Err(libc::EFAULT);
    }
    let mut text = Vec::with_capacity(128);
    let mut piece = [0; 1024];
    loop {
        // Never across the border of a page, because nothing may be behind it.
        let n = (4096 - from as usize % 4096).min(if text.is_empty() { 256 } else { piece.len() });
        let n = read_into(process, from, &mut piece[..n])?;
        if n == 0 {
            return Err(libc::EFAULT);
        }
        if let Some(end) = piece[..n].iter().position(|b| *b == 0) {
            text.extend(&piece[..end]);
            return if text.len() < limit { Ok(text) } else { Err(libc::ENAMETOOLONG) };
        }
        text.extend(&piece[..n]);
        if text.len() >= limit {
            return Err(libc::ENAMETOOLONG);
        }
        from += n as u64;
    }
}

/// The registers of a thread that stopped.
#[repr(C)]
#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
pub struct Regs {
    pub x: [u64; 31],
    pub sp: u64,
    pub pc: u64,
    pub state: u64,
}

impl Regs {
    /// The number of the system call that a thread makes.
    pub fn call(&self) -> i64 {
        self.x[8] as i32 as i64
    }
}

pub mod trace {
    use super::*;

    pub const CONT: i32 = 7;
    pub const SYSCALL: i32 = 24;
    pub const LISTEN: i32 = 0x4208;
    const POKEDATA: i32 = 5;
    const GETEVENTMSG: i32 = 0x4201;
    const GETSIGINFO: i32 = 0x4202;
    const GETREGSET: i32 = 0x4204;
    const SETREGSET: i32 = 0x4205;
    const SEIZE: i32 = 0x4206;
    const PRSTATUS: u64 = 1;
    const SYSTEM_CALL: u64 = 0x404;

    pub mod event {
        pub const FORK: i32 = 1;
        pub const VFORK: i32 = 2;
        pub const CLONE: i32 = 3;
        pub const EXEC: i32 = 4;
        pub const SECCOMP: i32 = 7;
        pub const STOP: i32 = 128;
    }

    fn ptrace(what: i32, thread: i32, at: u64, data: u64) -> Result<i64, Errno> {
        check(unsafe { libc::syscall(libc::SYS_ptrace, what as i64, thread as i64, at, data) } as i64)
    }

    /// Follows a process and everything it starts. All of it ends with whoever called this.
    pub fn seize(process: i32) -> Result<(), Errno> {
        // System calls marked, forks, threads and programs reported, filtered calls reported, killed with the tracer.
        const OPTIONS: u64 = 1 | 1 << 1 | 1 << 2 | 1 << 3 | 1 << 4 | 1 << 7 | 1 << 20;
        ptrace(SEIZE, process, 0, OPTIONS).map(drop)
    }

    pub fn resume(how: i32, thread: i32, signal: i32) -> Result<(), Errno> {
        ptrace(how, thread, 0, signal as u64).map(drop)
    }

    pub fn message(thread: i32) -> Result<i32, Errno> {
        let mut message = 0u64;
        ptrace(GETEVENTMSG, thread, 0, &raw mut message as u64)?;
        Ok(message as i32)
    }

    /// Whether the system forbids the call that a thread has just got `SIGSYS` for. Browsers and others bring filters of
    /// their own, which give a number along with the signal, and they have a handler that knows what to do.
    pub fn is_forbidden(thread: i32) -> Result<bool, Errno> {
        const BY_FILTER: i32 = 1;
        let mut info: libc::siginfo_t = unsafe { std::mem::zeroed() };
        ptrace(GETSIGINFO, thread, 0, &raw mut info as u64)?;
        Ok(info.si_code == BY_FILTER && info.si_errno == 0)
    }

    pub fn regs(thread: i32) -> Result<Regs, Errno> {
        let mut regs = Regs::default();
        let mut vector = libc::iovec { iov_base: (&raw mut regs).cast(), iov_len: size_of::<Regs>() };
        ptrace(GETREGSET, thread, PRSTATUS, &raw mut vector as u64)?;
        Ok(regs)
    }

    pub fn set_regs(thread: i32, regs: &Regs) -> Result<(), Errno> {
        let vector = libc::iovec { iov_base: (&raw const *regs).cast_mut().cast(), iov_len: size_of::<Regs>() };
        ptrace(SETREGSET, thread, PRSTATUS, &raw const vector as u64).map(drop)
    }

    /// Makes the kernel skip the system call that a thread is about to make.
    pub fn skip_call(thread: i32) -> Result<(), Errno> {
        let number = -1i32;
        let vector = libc::iovec { iov_base: (&raw const number).cast_mut().cast(), iov_len: 4 };
        ptrace(SETREGSET, thread, SYSTEM_CALL, &raw const vector as u64).map(drop)
    }

    /// Writes a number as a debugger does, which makes a stack grow where a program would have made it grow.
    pub fn poke(thread: i32, at: u64, word: u64) -> Result<(), Errno> {
        ptrace(POKEDATA, thread, at, word).map(drop)
    }

    /// Waits for one thread, or for any with `-1`. Gives its number and what happened to it, or `EINTR` when a signal came
    /// first.
    pub fn wait(thread: i32) -> Result<(i32, i32), Errno> {
        const ALL: i32 = 0x4000_0000;
        let mut status = 0;
        check(unsafe { libc::waitpid(thread, &mut status, ALL) }).map(|thread| (thread as i32, status))
    }
}

/// Closes a file of the kernel when it is dropped.
pub struct Fd(pub RawFd);

impl Drop for Fd {
    fn drop(&mut self) {
        unsafe { libc::close(self.0) };
    }
}

/// Lets a call that the system forbids fail, instead of ending the program. Android forbids apps some calls with a
/// signal, and which ones depends on its version.
#[cfg(target_arch = "aarch64")]
pub fn survive_forbidden_calls() {
    extern "C" fn refuse(_: i32, _: *mut libc::siginfo_t, context: *mut libc::c_void) {
        // The kernel gave this handler a context of its own to change.
        unsafe { (*context.cast::<libc::ucontext_t>()).uc_mcontext.regs[0] = -i64::from(libc::ENOSYS) as _ };
    }
    unsafe {
        let mut action: libc::sigaction = std::mem::zeroed();
        action.sa_sigaction = refuse as *const () as usize;
        action.sa_flags = libc::SA_SIGINFO;
        libc::sigaction(libc::SIGSYS, &action, std::ptr::null_mut());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn memory_is_the_same_as_a_file() {
        let me = std::process::id() as i32;
        let mut text = *b"one two";
        let at = text.as_mut_ptr() as u64;
        assert_eq!(read(me, at, 7).unwrap(), b"one two");
        write(me, at, b"ONE").unwrap();
        let mut read = [0; 7];
        assert_eq!(read_file_of(me, at, &mut read), Ok(7));
        assert_eq!(&read, b"ONE two");
        assert_eq!(write_file_of(me, at + 4, b"TWO"), Ok(3));
        assert_eq!(read_text(me, at, 3), Err(libc::ENAMETOOLONG));
        assert_eq!(&std::hint::black_box(text), b"ONE TWO");
        // Nothing is ever at the beginning.
        assert_eq!(read_file_of(me, 8, &mut read), Err(libc::EFAULT));
        assert_eq!(write_file_of(me, 8, b"x"), Err(libc::EFAULT));
        assert_eq!(super::read(me, 8, 1), Err(libc::EFAULT));
    }
}
