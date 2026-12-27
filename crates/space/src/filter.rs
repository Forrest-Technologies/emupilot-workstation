//! Tells the kernel which system calls of a space are interesting. All others run at full speed, unseen.

use crate::{
    load::OURS,
    sys::{Errno, check},
};

pub const OPENAT2: i64 = 437;
pub const FACCESSAT2: i64 = 439;
pub const FCHMODAT2: i64 = 452;
pub const IO_URING_SETUP: i64 = 425;
pub const LANDLOCK_CREATE_RULESET: i64 = 444;

/// Those that name files, sockets or users. The most frequent ones come first, as the kernel compares in this order. The
/// one that is missing, `openat`, comes before all of them.
pub const CALLS: &[i64] = &[
    libc::SYS_newfstatat,
    libc::SYS_fstat,
    libc::SYS_statx,
    libc::SYS_faccessat,
    FACCESSAT2,
    libc::SYS_readlinkat,
    libc::SYS_execve,
    libc::SYS_getuid,
    libc::SYS_geteuid,
    libc::SYS_getgid,
    libc::SYS_getegid,
    libc::SYS_getcwd,
    libc::SYS_uname,
    libc::SYS_chdir,
    libc::SYS_mkdirat,
    libc::SYS_unlinkat,
    libc::SYS_renameat,
    libc::SYS_renameat2,
    libc::SYS_linkat,
    libc::SYS_symlinkat,
    libc::SYS_mknodat,
    libc::SYS_fchmodat,
    FCHMODAT2,
    libc::SYS_fchownat,
    libc::SYS_fchown,
    libc::SYS_utimensat,
    libc::SYS_truncate,
    libc::SYS_statfs,
    libc::SYS_inotify_add_watch,
    libc::SYS_connect,
    libc::SYS_bind,
    libc::SYS_getsockname,
    libc::SYS_getpeername,
    libc::SYS_setxattr,
    libc::SYS_lsetxattr,
    libc::SYS_fsetxattr,
    libc::SYS_getxattr,
    libc::SYS_lgetxattr,
    libc::SYS_listxattr,
    libc::SYS_llistxattr,
    libc::SYS_removexattr,
    libc::SYS_lremovexattr,
    libc::SYS_execveat,
    libc::SYS_chroot,
    libc::SYS_sched_getaffinity,
    libc::SYS_sched_setaffinity,
    libc::SYS_setuid,
    libc::SYS_setgid,
    libc::SYS_setreuid,
    libc::SYS_setregid,
    libc::SYS_setresuid,
    libc::SYS_setresgid,
    libc::SYS_getresuid,
    libc::SYS_getresgid,
    libc::SYS_setfsuid,
    libc::SYS_setfsgid,
    libc::SYS_getgroups,
    libc::SYS_setgroups,
    libc::SYS_capget,
    libc::SYS_capset,
    // These would reach files without being seen here, or keep programs from files that the space has elsewhere. Programs
    // do without them when they are not there.
    LANDLOCK_CREATE_RULESET,
    OPENAT2,
    IO_URING_SETUP,
    libc::SYS_name_to_handle_at,
];

const LOAD: u16 = 0x20;
const EQUAL: u16 = 0x15;
const RETURN: u16 = 0x06;
const ALLOW: u32 = 0x7fff_0000;
const TRACE: u32 = 0x7ff0_0000;
/// `AUDIT_ARCH_AARCH64`
const ARCH: u32 = 0xc000_00b7;

/// Subjects of `prctl` that are about rights a space only pretends to have, or that would hide a process from the one that
/// has to look into it.
pub const SUBJECTS: &[i32] = &[
    libc::PR_SET_DUMPABLE,
    libc::PR_SET_KEEPCAPS,
    libc::PR_CAPBSET_DROP,
    libc::PR_SET_SECUREBITS,
    libc::PR_CAP_AMBIENT,
];

/// The index of an argument, and the values that it should have.
type Condition = (u32, &'static [i32]);

/// Calls that are of interest only when each of these conditions holds.
const CONDITIONS: &[(i64, &[Condition])] = &[
    // Who is at the other end.
    (libc::SYS_getsockopt, &[(1, &[libc::SOL_SOCKET]), (2, &[libc::SO_PEERCRED])]),
    // What sudo and others report to. Without a kernel that has this, they go on without a word.
    (libc::SYS_socket, &[(0, &[libc::AF_NETLINK]), (2, &[libc::NETLINK_AUDIT])]),
    (libc::SYS_prctl, &[(0, SUBJECTS)]),
    // Who somebody is can go along with a message. Those who send that do it like this, as D-Bus does.
    (libc::SYS_sendmsg, &[(2, &[libc::MSG_NOSIGNAL])]),
];

/// Where the filter goes on.
#[derive(Clone, Copy)]
enum To {
    Next,
    Line(usize),
    Allow,
    Trace,
}

/// The filter as the kernel wants it.
fn program() -> Vec<libc::sock_filter> {
    let argument = |index: u32| 16 + 8 * index;
    let is = |value: i64, yes: To, no: To| (EQUAL, yes, no, value as u32);
    let load = |at: u32| (LOAD, To::Next, To::Next, at);
    // Programs for other processors have other numbers, and there are none of those here.
    let mut lines = vec![load(4), is(ARCH.into(), To::Next, To::Allow), load(0)];
    // The most frequent one of all. Those that load a program are not its own.
    lines.extend([
        is(libc::SYS_openat, To::Next, To::Line(6)),
        load(argument(3)),
        is(OURS.into(), To::Allow, To::Trace),
    ]);
    lines.extend(CALLS.iter().map(|call| is(*call, To::Trace, To::Next)));
    for (call, conditions) in CONDITIONS {
        let length: usize = conditions.iter().map(|(_, values)| 1 + values.len()).sum();
        lines.push(is(*call, To::Next, To::Line(lines.len() + 1 + length)));
        for (at, (index, values)) in conditions.iter().enumerate() {
            let then = lines.len() + 1 + values.len();
            lines.push(load(argument(*index)));
            lines.extend(values.iter().enumerate().map(|(n, value)| {
                let yes = if at + 1 == conditions.len() { To::Trace } else { To::Line(then) };
                let no = if n + 1 == values.len() { To::Allow } else { To::Next };
                is((*value).into(), yes, no)
            }));
        }
    }
    let end = lines.len();
    let mut program = Vec::new();
    for (at, (code, yes, no, k)) in lines.into_iter().enumerate() {
        let steps = |to| match to {
            To::Next => 0,
            To::Line(line) => line - at - 1,
            To::Allow => end - at - 1,
            To::Trace => end - at,
        };
        program.push(libc::sock_filter { code, jt: steps(yes) as u8, jf: steps(no) as u8, k });
    }
    program.extend([ALLOW, TRACE].map(|k| libc::sock_filter { code: RETURN, jt: 0, jf: 0, k }));
    program
}

/// Reports `CALLS` of this process and of everything it starts to the process that traces it.
pub fn install() -> Result<(), Errno> {
    let mut program = program();
    let program = libc::sock_fprog { len: program.len() as u16, filter: program.as_mut_ptr() };
    unsafe {
        check(libc::prctl(libc::PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0))?;
        check(libc::prctl(libc::PR_SET_SECCOMP, 2, &raw const program))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What the kernel does with the filter.
    fn run(call: i64, args: [u32; 4]) -> u32 {
        let program = program();
        let data = |at: u32| match at {
            0 => call as u32,
            4 => ARCH,
            at => args[(at as usize - 16) / 8],
        };
        let (mut at, mut value) = (0, 0);
        loop {
            let line = &program[at];
            at += 1;
            match line.code {
                LOAD => value = data(line.k),
                EQUAL => at += usize::from(if value == line.k { line.jt } else { line.jf }),
                _ => return line.k,
            }
        }
    }

    #[test]
    fn only_what_matters_is_reported() {
        assert!(program().len() < 250, "a jump has to fit into a byte");
        assert!(CALLS.iter().chain([&libc::SYS_openat]).all(|call| run(*call, [0; 4]) == TRACE));
        assert_eq!(run(libc::SYS_openat, [0, 0, 0, OURS]), ALLOW);
        for call in [libc::SYS_read, libc::SYS_write, libc::SYS_mmap, libc::SYS_futex, libc::SYS_ioctl] {
            assert_eq!(run(call, [0; 4]), ALLOW);
        }
        let (socket, peer) = (libc::SOL_SOCKET as u32, libc::SO_PEERCRED as u32);
        assert_eq!(run(libc::SYS_getsockopt, [3, socket, peer, 0]), TRACE);
        assert_eq!(run(libc::SYS_getsockopt, [3, socket, 4, 0]), ALLOW);
        assert_eq!(run(libc::SYS_getsockopt, [3, 6, peer, 0]), ALLOW);
        assert_eq!(run(libc::SYS_socket, [libc::AF_NETLINK as u32, 3, 9, 0]), TRACE);
        assert_eq!(run(libc::SYS_socket, [libc::AF_NETLINK as u32, 3, 0, 0]), ALLOW);
        assert_eq!(run(libc::SYS_socket, [libc::AF_INET as u32, 1, 9, 0]), ALLOW);
        assert!(SUBJECTS.iter().all(|subject| run(libc::SYS_prctl, [*subject as u32, 0, 0, 0]) == TRACE));
        assert_eq!(run(libc::SYS_prctl, [libc::PR_SET_NAME as u32, 0, 0, 0]), ALLOW);
        assert_eq!(run(libc::SYS_sendmsg, [3, 0, libc::MSG_NOSIGNAL as u32, 0]), TRACE);
        assert_eq!(run(libc::SYS_sendmsg, [3, 0, libc::MSG_DONTWAIT as u32, 0]), ALLOW);
    }
}
