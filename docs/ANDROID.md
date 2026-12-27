# How EmuPilot works on Android

What the app does and how to use it is in its [README](../crates/android/README.md). This is about how it does that, why it was made that way, and what comes next.

## The idea

Android has a Linux kernel and hides it. Termux showed what is possible without root: a terminal with thousands of packages. But these packages are built for the libraries and the folders of Android, so what is not among them has to be ported first. Whole distributions run in proot, one level further inside, where the commands of Android, the add-ons for the hardware and the other distributions are out of reach or need scripts of one's own.

EmuPilot turns that around. There is no main system that everything else lives in. Debian, Arch, Android itself, Android with the rights of adb, and the hardware of the device are places next to each other, and `on PLACE COMMAND` goes from any of them to any other, with pipes, terminals and exit codes.

## Programs in a space

A space is a folder with the files of a Linux system, usually from a container image. Its programs run directly on the kernel. [crates/space](../crates/space/src/lib.rs) makes them believe that this folder is the whole computer, and works in three parts.

**Following.** A small program, the helper, starts the programs of a space and follows them with ptrace. A seccomp filter tells the kernel which system calls matter: those that name files, sockets, users or programs. Only they stop, for some microseconds, while the helper translates what they mean. Reading, writing, memory, threads, time and everything else run as fast as without it. While a program makes such calls, it shares a processor core with the helper, because two of them would spend most of the time waking each other up ([pace.rs](../crates/space/src/pace.rs)).

**Paths.** The kernel cannot follow a link like `/bin -> /usr/bin` inside the space, since it would end up in the `/usr/bin` of the device. So [tree.rs](../crates/space/src/tree.rs) finds out where each path leads and gives the kernel the place on the device. Folders such as `/shared` and `/sdcard` are put into the space the same way. So are a few files in `/proc` that Android hides from apps and that many programs need.

**Starting programs.** An app made for Android 10 or later may map code from its own storage into memory, but not start a program from there. Termux avoids this by being made for Android 9. EmuPilot is made for the current one. It asks the kernel to start the only program it may start, the helper that came with the package. Before that runs one instruction of its own, a few lines of assembler take it out of memory and put the program there that was meant ([load.rs](../crates/space/src/load.rs)). For the program, everything looks as if it had been started the usual way.

Who a program believes to be is kept by the helper too ([users.rs](../crates/space/src/users.rs)): root can give files to others, `sudo`, `su` and services that change their user work, and a file with mode 600 is closed for other users of the space. All of it is make-believe. For the kernel there is one user, the app. **That is why a space is no sandbox.** A program that wants out gets out, and finds what the app may use, and no more.

Programs may bring filters of their own, as Firefox does for its sandbox. The kernel then asks both, and a call that such a filter refuses never gets to the helper. What Android forbids comes as the same signal as what they catch themselves, but without a number, and so the helper can tell which one of them it has to answer.

`on` is a link to the helper, which is why it can be the same everywhere: the helper that follows a program notices that it starts `on`, and gives the new process another tree, another user and another environment.

## More rights

What `adb shell` may do, an app may not. But whoever has these rights can start a program that keeps them. [power.rs](../crates/space/src/power.rs) is that program: started once with a computer, with wireless debugging on the device itself, with Shizuku or with root, it runs the commands of `on adb` and `on root` until the device restarts. Both sides first prove that they know a secret, because every app can reach the port that it listens on. The proof includes both ends of the connection, so it is worth nothing to an app that stands in between.

This is the idea of Shizuku, without needing it. Where Shizuku runs already, one line in its shell starts the service.

## Programs with windows

A display is an X server in the space, Xvnc of TigerVNC, from the packages of the system that is there. A script that every Linux understands installs and starts it ([desktop.sh](../crates/space/src/desktop.sh)). The picture comes over a socket in the folder of the app, with the protocol that the consoles of machines use too, so the app shows both with the same code. Programs of all spaces find the displays in `/tmp/.X11-unix`, where every X program looks.

A second connection speaks X11 itself ([windows.rs](../crates/android/src/windows.rs)): it lists windows for the app and for agents, and says how large letters are. When a program runs alone, it is also the window manager, a small one that gives each window the whole display and puts dialogs in the middle.

## The hardware and the screen

Parts of Android only exist for Java. [java.rs](../crates/android/src/java.rs) calls most of them from Rust. What has to be a class because Android wants to call it is in [six small files](../crates/android/java/com/forresttechnologies/emupilot): the window, the input method, the service that keeps programs alive, the accessibility service, the file provider, and callbacks of sensors and voices. They decide nothing. So the app is not Rust alone, and cannot be: Android starts classes, not functions.

The screen of the device can be used in two ways that need different consent: with the rights of adb (`input`, `screencap`, `uiautomator`) or with the accessibility service. Tools take whichever there is, and say what is missing when there is none.

## Agents

The MCP server is the one of the desktop ([crates/mcp](../crates/mcp/src/lib.rs)) with the tools for spaces and the device in addition. It has two doors:

- **HTTP**, Streamable HTTP in the versions 2026-07-28 and before, off at first. It wants the token with each request, and refuses requests that come from pages in a browser. It never moves to another port by itself, since agents would tell the token to whoever is at the old one.
- **A Unix socket** between the spaces, which only programs of the app can reach. `on phone mcp` connects an agent with it, and `on phone` is a client of the same server that turns words into requests. A new tool is a new command without another line of code.

What agents run is a job that can be followed, or a window that the user sees and can type into.

Each tool says whether it only looks, sees something private, or changes something. [watch.rs](../crates/android/src/watch.rs) stands between the server and the tools: it writes down each step, asks the user when that is wanted, and lets nothing change while they have control. Agents wait for an answer for less than a minute, because many give up then. After that they are told to come again, and the answer holds for ten minutes.

A desktop of a space and a machine are the same to the tools that use mouse and keyboard ([seat.rs](../crates/mcp/src/tools/seat.rs)), so an agent that knows one knows the other.

## Compared with others

| | EmuPilot | Termux | Linux Terminal of Android |
| --- | --- | --- | --- |
| Packages | Those of any distribution for ARM64 | Its own, built for Android. Distributions with proot-distro | Those of Debian |
| Several systems at once, from one prompt | Yes, with `on` | With scripts of one's own | No |
| Commands of Android | `on android`, `on adb`, `on root` | Those of the app; rish or su for more | No, it is a virtual machine |
| Programs with windows | Built in | With Termux:X11 or a VNC viewer, apps of their own | Since Android 16 QPR2, on some devices |
| Hardware | Built in: `on phone` | Termux:API, an app of its own, which can do more | No |
| Isolation | None between spaces. Emulated machines for what needs it | None | A virtual machine, at full speed |
| Own kernel, Docker | Only in an emulated machine, slow | No | Yes |
| Devices | ARM64, Android 9 and later | ARM and x86, Android 7 and later | Those whose maker allows it, with Android 15 and later |
| Agents (MCP) | Built in, with a question before changes | No | No |
| License | Apache-2.0 | GPL-3.0 | Apache-2.0 |

Where the others are better today: Termux has more than ten years of users, scripts and add-ons, its native packages do not pay for translated paths, and Termux:API reads messages and contacts and takes photos. The Linux Terminal of Android has its own kernel at full speed. For servers that work with many small files, it is the better place on the devices that have it. EmuPilot is for those who want all of it in one shell, on the device they have.

## What was decided against

- **Making the app for an old Android**, so that programs may be started from storage. It is the easy way, but it depends on an exception, and with each version Android refuses to install more of the old apps.
- **Only an LD_PRELOAD library.** It is faster, but it does nothing for programs without libc, such as those in Go, and has to be made for every libc.
- **User namespaces.** They would make most of this unnecessary, but Android does not let apps create them.
- **AVF**, the virtual machines that Android offers. Apps from outside the system may not use it without a permission that only adb can give, and few devices have it. It would make a good engine for [machines](../crates/android/README.md#machines) there, see below.

## What comes next

In this order, unless somebody with a good reason or a pull request comes along:

1. **Phones.** Tests on real devices from several makers, above all those that change how Android treats programs in the background.
2. **Speed with many small files.** Remembering where folders lead, so that paths that were seen before cost less.
3. **The camera, messages and contacts** in `on phone`, each with the permission of Android for it.
4. **Sound and the graphics processor** for programs with windows, and Wayland.
5. **Start with the device**, and shortcuts on the home screen for a command.
6. **Machines at hardware speed** where the device has AVF and the user gave the rights of adb.
7. **Pairing without a terminal.** The app does it itself, and starts the service again after a restart as soon as there is Wi-Fi.
8. **TalkBack** for the app itself, and fonts for Chinese, Japanese, Korean and emoji.

[CONTRIBUTING.md](../CONTRIBUTING.md) says how to build and test it.
