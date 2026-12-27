//! Runs programs in spaces that are made of a few programs of this computer, so nothing has to be downloaded.

#![cfg(all(target_os = "linux", target_arch = "aarch64"))]

use std::{
    collections::BTreeSet,
    io::{Read, Write},
    os::unix::process::CommandExt,
    path::{Path, PathBuf},
    process::{Command, Output},
};

use emupilot_space::pty::{Session, Size, Start, pour};

const PROGRAMS: &[&str] = &[
    "sh", "bash", "cat", "chmod", "chown", "echo", "env", "id", "ln", "ls", "mkdir", "readlink", "rm", "sleep", "stat",
    "tr", "uname",
];

struct Place(PathBuf);

impl Drop for Place {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn found(program: &str) -> PathBuf {
    let paths = ["/usr/bin", "/bin"].map(|folder| Path::new(folder).join(program));
    paths.into_iter().find(|path| path.exists()).unwrap_or_else(|| panic!("This test needs {program}"))
}

impl Place {
    /// A shelf with the spaces `one` and `two`.
    fn new() -> Self {
        let place = Self(std::env::temp_dir().join(format!("emupilot-space-{}", uuid::Uuid::new_v4())));
        let root = place.0.join("source");
        let copy = |from: &Path, to: &Path| {
            let to = root.join(to.strip_prefix("/").unwrap());
            std::fs::create_dir_all(to.parent().unwrap()).unwrap();
            std::fs::copy(from, to).unwrap();
        };
        let mut libraries = BTreeSet::new();
        for program in PROGRAMS {
            let program = found(program);
            let said = Command::new("ldd").arg(&program).output().unwrap().stdout;
            let words = String::from_utf8(said).unwrap();
            libraries.extend(words.split_whitespace().filter(|w| w.starts_with('/')).map(PathBuf::from));
            copy(&program, &Path::new("/usr/bin").join(program.file_name().unwrap()));
        }
        // This test itself, for what no program does alone.
        let own = std::env::current_exe().unwrap();
        let said = Command::new("ldd").arg(&own).output().unwrap().stdout;
        let words = String::from_utf8(said).unwrap();
        libraries.extend(words.split_whitespace().filter(|w| w.starts_with('/')).map(PathBuf::from));
        copy(&own, Path::new("/usr/bin/inside"));
        for library in &libraries {
            copy(library, library);
        }
        for folder in ["etc", "root", "tmp", "home/ann"] {
            std::fs::create_dir_all(root.join(folder)).unwrap();
        }
        if !root.join("bin").exists() {
            std::os::unix::fs::symlink("/usr/bin", root.join("bin")).unwrap();
        }
        let users = "root:x:0:0:root:/root:/bin/sh\nann:x:1000:1000::/home/ann:/bin/bash\n";
        std::fs::write(root.join("etc/passwd"), users).unwrap();
        std::fs::write(root.join("etc/group"), "root:x:0:\nann:x:1000:\n").unwrap();
        let archive = place.0.join("small.tar.gz");
        // Everything is of root, whoever runs this test.
        let mut tar = Command::new("tar");
        let made = tar.args(["--owner=0", "--group=0", "-czf"]).arg(&archive).arg("-C").arg(&root).arg(".").status();
        let made = made.unwrap();
        assert!(made.success());
        for name in ["one", "two"] {
            let made = place.helper(&["new", archive.to_str().unwrap(), name]);
            assert!(made.status.success(), "{}", String::from_utf8_lossy(&made.stderr));
        }
        place
    }

    fn command(&self, args: &[&str]) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_emupilot-space"));
        command.env("EMUPILOT_SHELF", self.0.join("shelf")).args(args);
        // Android starts apps with this, so that nobody else can open what they make.
        let strict = || {
            unsafe { libc::umask(0o077) };
            Ok(())
        };
        unsafe { command.pre_exec(strict) };
        command
    }

    fn helper(&self, args: &[&str]) -> Output {
        self.command(args).output().unwrap()
    }

    /// What a script of the shell says in the first space, and its result.
    fn script(&self, options: &[&str], script: &str) -> (String, i32) {
        let args = [&["run"], options, &["one", "sh", "-c", script]].concat();
        let output = self.helper(&args);
        let text = [output.stdout, output.stderr].concat();
        (String::from_utf8(text).unwrap().trim_end().to_string(), output.status.code().unwrap())
    }

    fn says(&self, script: &str) -> String {
        self.script(&[], script).0
    }
}

/// One line of a filter for system calls.
fn line(code: u16, jt: u8, k: i64) -> libc::sock_filter {
    libc::sock_filter { code, jt, jf: 0, k: k as u32 }
}

/// Forbids some calls to this process with a signal, as Android does with every app.
fn forbid_as_android() -> std::io::Result<()> {
    let mut lines = [
        line(0x20, 0, 0),
        line(0x15, 2, libc::SYS_accept),
        line(0x15, 1, libc::SYS_mount),
        line(0x06, 0, 0x7fff_0000),
        line(0x06, 0, 0x0003_0000),
    ];
    let filter = libc::sock_fprog { len: lines.len() as u16, filter: lines.as_mut_ptr() };
    let is_done = unsafe {
        libc::prctl(libc::PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0) == 0
            && libc::prctl(libc::PR_SET_SECCOMP, 2, &raw const filter) == 0
    };
    if is_done { Ok(()) } else { Err(std::io::Error::last_os_error()) }
}

/// Is not run by itself, but in a space.
#[test]
#[ignore = "runs in a space"]
fn inside() {
    use std::sync::atomic::{AtomicI32, Ordering::SeqCst};
    if std::env::var_os("EMUPILOT_INSIDE").is_none() {
        return;
    }

    // Who somebody is can go along with a message.
    let ids = unsafe { [libc::getpid() as u32, libc::getuid(), libc::getgid()] };
    let mut ends = [0; 2];
    assert_eq!(unsafe { libc::socketpair(libc::AF_UNIX, libc::SOCK_STREAM, 0, ends.as_mut_ptr()) }, 0);
    let send = |ids: [u32; 3]| unsafe {
        let mut along = [28u32, 0, libc::SOL_SOCKET as u32, libc::SCM_CREDENTIALS as u32, ids[0], ids[1], ids[2], 0];
        let before = along;
        let mut part = libc::iovec { iov_base: c"x".as_ptr().cast_mut().cast(), iov_len: 1 };
        let mut message: libc::msghdr = std::mem::zeroed();
        (message.msg_iov, message.msg_iovlen) = (&mut part, 1);
        (message.msg_control, message.msg_controllen) = (along.as_mut_ptr().cast(), 32);
        let sent = libc::sendmsg(ends[0], &message, libc::MSG_NOSIGNAL);
        assert_eq!(along, before);
        sent
    };
    assert_eq!(send(ids), 1);
    assert_eq!(send([ids[0], ids[1] + 1, ids[2]]), if ids[1] == 0 { 1 } else { -1 });

    // Programs can have a filter of their own, as browsers do, and a handler for what it finds.
    static GOT: AtomicI32 = AtomicI32::new(0);
    extern "C" fn answer(_: i32, info: *mut libc::siginfo_t, context: *mut libc::c_void) {
        unsafe {
            GOT.store((*info).si_errno, SeqCst);
            (*context.cast::<libc::ucontext_t>()).uc_mcontext.regs[0] = 4242;
        }
    }
    let mut lines = [
        line(0x20, 0, 0),
        line(0x15, 2, libc::SYS_getppid),
        line(0x15, 2, libc::SYS_mkdirat),
        line(0x06, 0, 0x7fff_0000),
        line(0x06, 0, 0x0003_0007),
        line(0x06, 0, 0x0005_0000 | i64::from(libc::EXDEV)),
    ];
    let filter = libc::sock_fprog { len: lines.len() as u16, filter: lines.as_mut_ptr() };
    unsafe {
        let mut action: libc::sigaction = std::mem::zeroed();
        action.sa_sigaction = answer as *const () as usize;
        action.sa_flags = libc::SA_SIGINFO;
        assert_eq!(libc::sigaction(libc::SIGSYS, &action, std::ptr::null_mut()), 0);
        assert_eq!(libc::prctl(libc::PR_SET_SECCOMP, 2, &raw const filter), 0);
        assert_eq!((libc::getppid(), GOT.load(SeqCst)), (4242, 7));
    }
    assert_eq!(std::fs::create_dir("/tmp/new").unwrap_err().raw_os_error(), Some(libc::EXDEV));
    // What the system forbids is something else, and never gets to that handler.
    let error = || std::io::Error::last_os_error().raw_os_error();
    assert_eq!((unsafe { libc::syscall(libc::SYS_accept, -1, 0, 0) }, error()), (-1, Some(libc::EBADF)));
    assert_eq!((unsafe { libc::syscall(libc::SYS_mount, 0, c"/tmp".as_ptr(), 0, 0, 0) }, error()), {
        (-1, Some(libc::EPERM))
    });
    assert_eq!(GOT.load(SeqCst), 7);
    // The space is the same as before.
    assert!(std::fs::read_to_string("/etc/passwd").unwrap().starts_with("root:x:0"));
    assert_eq!(unsafe { libc::getuid() }, ids[1]);
    println!("All of it works.");
}

#[test]
fn programs_run_in_spaces() {
    let place = Place::new();

    // Somebody else than on the device, in another place.
    assert_eq!(place.says("id -u; id -gn; uname -n; echo $HOME"), "0\nroot\none\n/root");
    assert_eq!(place.script(&["--user", "ann"], "id -un; echo $HOME").0, "ann\n/home/ann");
    assert_eq!(place.says("exit 3"), "");
    assert_eq!(place.script(&[], "exit 3").1, 3);
    assert_eq!(place.script(&[], "kill -9 $$").1, 137);

    // What the app makes for a space, and what its programs make, can be opened by everybody in it.
    let modes = "cd /tmp; mkdir new; echo a > new/a; stat -c %a / /etc/hosts /etc/resolv.conf /shared new new/a";
    assert_eq!(place.says(modes), "755\n644\n644\n755\n755\n644");
    assert_eq!(place.script(&["--user", "ann"], "cat /etc/hostname /tmp/new/a").0, "one\na");

    // Files belong to whom they were given, and links stay inside.
    let owned = "cd /tmp; echo a > a; chown 1000:1000 a; chmod 4750 a; stat -c '%u %g %a' a; ls -n a | cat > /dev/null";
    assert_eq!(place.says(owned), "1000 1000 4750");
    assert_eq!(place.says("cd /tmp; echo a > r; chmod 0 r; chown 7:8 r; stat -c '%u %g %a' r"), "7 8 0");
    assert_eq!(place.says("ln -s /etc/passwd /tmp/link; readlink -f /tmp/link; cat /tmp/link"), {
        let users = place.says("cat /etc/passwd");
        format!("/etc/passwd\n{users}")
    });
    assert_eq!(place.says("cd /tmp; ln -s ../../../../etc up; cd -P up; pwd"), "/etc");
    assert_eq!(place.script(&["--user", "ann"], "echo x > /etc/passwd").1, 2);
    assert_eq!(place.says("echo secret > /root/mine; chmod 600 /root/mine; cat /root/mine"), "secret");
    assert!(place.script(&["--user", "ann"], "cat /root/mine").0.ends_with("Permission denied"));
    // What is in a folder is as safe as the folder.
    let hidden = "mkdir -p /root/deep/er; echo x > /root/deep/er/file; chmod 700 /root/deep";
    assert_eq!(place.says(hidden), "");
    let ann = |script: &str| place.script(&["--user", "ann"], script).1;
    assert_eq!(ann("cat /root/deep/er/file"), 1);
    assert_eq!(ann("rm -f /etc/group"), 1);
    assert_eq!(ann("chmod 777 /etc/group"), 1);
    assert_eq!(ann("ln -s /etc /usr/mine"), 1);
    assert_eq!(place.says("echo root > /tmp/of-root; stat -c %a /tmp"), "1777");
    assert_eq!(ann("rm -f /tmp/of-root"), 1);
    assert_eq!(
        place.script(&["--user", "ann"], "echo a > /tmp/b; rm /tmp/b; echo c > /shared/c; cat /shared/c").0,
        "c"
    );

    // Some kinds of files cannot carry a mark that says whose they are.
    let link = "cd /tmp && ln -s x l && stat -c %U l && rm l";
    assert_eq!(place.script(&["--user", "ann"], link), ("ann".into(), 0));
    assert_eq!(place.says("ln -s passwd /etc/link; stat -c %U /etc/link"), "root");
    assert_eq!(ann("rm -f /etc/link"), 1);

    // What only some programs do, tried by a part of this test.
    for user in ["root", "ann"] {
        let test = "EMUPILOT_INSIDE=1 inside inside --exact --ignored --nocapture";
        for on_android in [false, true] {
            let mut command = place.command(&["run", "--user", user, "one", "sh", "-c", test]);
            if on_android {
                unsafe { command.pre_exec(forbid_as_android) };
            }
            let output = command.output().unwrap();
            let text = String::from_utf8_lossy(&output.stdout) + String::from_utf8_lossy(&output.stderr);
            assert!(output.status.success() && text.contains("All of it works."), "{user} {on_android}: {text}");
        }
    }

    // They find themselves, and scripts find their shell.
    assert_eq!(place.says("exec readlink /proc/self/exe"), "/usr/bin/readlink");
    let script = "cd /tmp; echo '#!/bin/bash' > s; echo 'echo $0 $1 $BASH' >> s; chmod +x s; ./s x";
    assert_eq!(place.says(script), "./s x /bin/bash");
    assert_eq!(place.says("nothing-like-this 2> /dev/null; echo $?"), "127");

    // Spaces work together, in the same terminal and with the same pipes.
    assert_eq!(place.says("echo abc | on two tr a-c x-z; on two uname -n"), "xyz\ntwo");
    assert_eq!(place.says("on two sh -c 'on one uname -n; exit 4'; echo $?"), "one\n4");
    assert!(place.says("on three").contains("There is no space 'three'"));

    // What is left behind ends as well.
    let started = std::time::Instant::now();
    assert_eq!(place.says("sleep 30 > /dev/null 2>&1 & echo done"), "done");
    assert!(started.elapsed().as_secs() < 20);

    assert!(place.helper(&["delete", "one"]).status.success());
    assert!(!place.0.join("shelf/one").exists());
}

/// All that was written in a terminal whose programs have ended.
fn all(session: &Session) -> String {
    let mut text = Vec::new();
    let read = pour(session.screen().unwrap(), |piece| {
        text.extend(piece);
        Ok(())
    });
    read.unwrap();
    String::from_utf8(text).unwrap()
}

#[test]
fn terminals_stay_open_for_as_long_as_somebody_works_in_them() {
    let place = Place::new();
    let shelf = place.0.join("shelf");
    let helper = Path::new(env!("CARGO_BIN_EXE_emupilot-space"));
    let words = |script: &str| ["bash", "-c", script].map(String::from).to_vec();
    let session = |script: &str| {
        let words = words(script);
        let start =
            Start { helper, shelf: &shelf, space: "one", user: Some("ann"), folder: Some("/tmp"), words: &words };
        Session::start(start, Size { rows: 9, columns: 50 }).unwrap()
    };
    // With job control, like in the shells that people type into. Without it, the kernel hangs up on both.
    let script = "set -m; read line; echo $line; id -un; pwd; sleep 60 < /dev/null > /dev/null 2>&1 & disown; exit 6";
    let mut one = session(script);
    one.screen().unwrap().write_all(b"typed\n").unwrap();
    assert_eq!(one.end().unwrap()(), 6);
    assert_eq!(all(&one), "typed\r\ntyped\r\nann\r\n/tmp\r\n");
    std::thread::sleep(std::time::Duration::from_millis(300));
    assert!(one.runs(), "what is in the background goes on");
    one.close();
    drop(one);

    // A window that is closed takes along what only lives for it.
    let mut two = session("trap 'echo > gone; exit 2' HUP; echo ready; while :; do sleep 0.1; done");
    let mut said = [0; 7];
    two.screen().unwrap().read_exact(&mut said).unwrap();
    let end = two.end().unwrap();
    two.close();
    assert_eq!(end(), 2);
    assert_eq!(place.says("cat /tmp/gone; echo ."), "\n.");
    let missing = session("exec no-such-program 2> /dev/null");
    assert_eq!(missing.end().unwrap()(), 127);
}

#[test]
fn more_rights_can_be_used_from_every_space() {
    let place = Place::new();
    let helper = Path::new(env!("CARGO_BIN_EXE_emupilot-space"));
    assert!(place.says("on adb id").contains("is not running"));
    let said = String::from_utf8(place.helper(&["power"]).stdout).unwrap();
    let word = said.trim().rsplit(' ').next().unwrap().to_string();
    assert!(place.helper(&["power", &word]).status.success());
    let host = |command: &str| String::from_utf8(Command::new(command).output().unwrap().stdout).unwrap();
    assert_eq!(place.says("on adb uname") + "\n", host("uname"));
    assert_eq!(place.says("echo abc | on adb tr a-c x-z; on two on adb sh -c 'exit 4'; echo $?"), "xyz\n4");
    let start = Start { helper, shelf: &place.0.join("shelf"), space: "adb", user: None, folder: None, words: &[] };
    let shell = Session::start(start, Size { rows: 5, columns: 50 }).unwrap();
    shell
        .screen()
        .unwrap()
        .write_all(
            b"stty size; exit 7
",
        )
        .unwrap();
    assert_eq!(shell.end().unwrap()(), 7);
    assert!(all(&shell).contains("5 50"));
    assert!(place.helper(&["power", "--stop"]).status.success());
    assert!(place.says("on adb id").contains("is not running"));
}
