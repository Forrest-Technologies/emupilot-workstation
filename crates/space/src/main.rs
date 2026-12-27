//! The helper that starts and follows the programs of spaces. The app runs it, and so can anybody with a shell.

#[cfg(all(any(target_os = "linux", target_os = "android"), target_arch = "aarch64"))]
fn main() {
    let result = helper::main(std::env::args_os().skip(1).collect());
    std::process::exit(result.unwrap_or_else(|error| {
        eprintln!("emupilot-space: {error:#}");
        125
    }));
}

#[cfg(not(all(any(target_os = "linux", target_os = "android"), target_arch = "aarch64")))]
fn main() {
    eprintln!("emupilot-space: Spaces need an ARM64 device with Linux or Android.");
    std::process::exit(125);
}

#[cfg(all(any(target_os = "linux", target_os = "android"), target_arch = "aarch64"))]
mod helper {
    use std::{
        cell::Cell,
        collections::VecDeque,
        ffi::{OsStr, OsString},
        io::Write,
        os::unix::ffi::OsStrExt,
        path::PathBuf,
        time::Instant,
    };

    use anyhow::{Context, Result, bail};
    use emupilot_space::{
        images::{Progress, Source},
        phone,
        power::{self, Power},
        pty,
        space::{PHONE, POWERS, Shelf, word},
        trace::{Setup, Tracer, tell},
    };

    const HELP: &str = "\
emupilot-space [--shelf FOLDER] COMMAND

  list                       The spaces there are.
  new SOURCE [NAME]          Makes a space from a container image such as debian or ghcr.io/owner/name:tag,
                             or from a root file system as a file or an https link.
  run [OPTION]... NAME [COMMAND]...
                             Runs a command, or a shell. The name android stands for the device itself, and adb for
                             the device with more rights, once those were given. The name phone does what the command
                             of that name does.
    --user USER              Name or number, with a group behind a colon if it is another one than usual.
    --folder FOLDER          Where it begins.
    --env NAME=VALUE         One more variable. Can be given more than once.
    --linger                 Goes on until the last program has ended, not only the first.
    --report FILE-NUMBER     Writes the result of the first program there.
    --terminal               The first program gets the terminal for itself.
  delete NAME                Deletes a space with all that is in it.
  phone [WHAT] [VALUE]...    Uses the device itself through the app: its screen, sensors, notifications and more.
  power                      Says how more rights can be given, and which there are now.
  power PASS                 Gives the rights of whoever runs this, until the device restarts or --stop is given instead.

The folder with the spaces can also be given as EMUPILOT_SHELF.";

    pub fn main(args: Vec<OsString>) -> Result<i32> {
        let mut args = VecDeque::from(args);
        let mut next = |what: &str| args.pop_front().with_context(|| format!("{what} is missing."));
        let text = |word: OsString| word.into_string().ok().context("This is no text.");
        let mut command = text(next("The command").unwrap_or_default())?;
        let mut shelf = std::env::var_os("EMUPILOT_SHELF").map(PathBuf::from);
        if command == "--shelf" {
            shelf = Some(next("The folder")?.into());
            command = text(next("The command")?)?;
        }
        let shelf = || shelf.map(Shelf::new).context("It is not known where the spaces are. See --shelf.");
        match &command[..] {
            "" | "help" | "-h" | "--help" => println!("{HELP}"),
            // Said for somebody in a space who asked for something that is not there.
            "say" => {
                let code = text(next("The result")?)?.parse()?;
                let what = text(next("The text")?)?;
                if code == 0 {
                    println!("{what}")
                } else {
                    eprintln!("on: {what}")
                }
                return Ok(code);
            }
            // What the names of the device with more rights stand for.
            "as" => {
                let name = text(next("The name")?)?;
                let words = args.into_iter().map(|w| w.to_string_lossy().into_owned()).collect();
                return Power::of(&shelf()?)?.relay(words, name == POWERS[1], None);
            }
            PHONE => {
                let words = args.into_iter().map(|w| w.to_string_lossy().into_owned()).collect();
                return phone::run(&shelf()?, words);
            }
            "power" => match args.pop_front().map(text).transpose()?.as_deref() {
                None => {
                    let power = Power::of(&shelf()?)?;
                    match power.connect() {
                        Ok((service, _)) if service.is_root() => println!("The rights are those of root."),
                        Ok(_) => println!("The rights are those of adb."),
                        Err(_) => println!("{} power {}", std::env::current_exe()?.display(), power.word()),
                    }
                }
                Some("--stop") => Power::of(&shelf()?)?.stop()?,
                Some(pass) => power::serve(pass)?,
            },
            "list" => {
                for space in shelf()?.list() {
                    println!("{:<16} {}", space.name, space.source);
                }
            }
            "new" => {
                let source = text(next("The source")?)?;
                let name = match args.pop_front() {
                    Some(name) => text(name)?,
                    None => Source::parse(&source)?.name(),
                };
                let said = Cell::new(None::<Instant>);
                let listener = |Progress { what, done, total }: Progress| {
                    if done == total || said.get().is_none_or(|at| at.elapsed().as_millis() > 200) {
                        said.set(Some(Instant::now()));
                        let part = (done * 100).checked_div(total).map_or(String::new(), |part| format!("{part:>3}%"));
                        eprint!("\r{what} {part} {:.1} MB  ", done as f64 / 1e6);
                        let _ = std::io::stderr().flush();
                    }
                    true
                };
                let result = shelf()?.create(&name, &source, &listener);
                eprintln!();
                println!("{}", result?.name);
            }
            "delete" => shelf()?.delete(&text(next("The name")?)?)?,
            "run" => {
                let (mut user, mut folder, mut env) = (None, None, Vec::new());
                let (mut linger, mut report, mut terminal) = (false, None, false);
                let name = loop {
                    let option = text(next("The name")?)?;
                    match &option[..] {
                        "--user" | "-u" => user = Some(text(next("The user")?)?),
                        "--folder" => folder = Some(word(next("The folder")?)),
                        "--env" => env.push(word(next("The variable")?)),
                        "--linger" => linger = true,
                        "--terminal" => terminal = true,
                        "--report" => report = Some(text(next("The number")?)?.parse()?),
                        option if option.starts_with('-') => bail!("There is no option {option}."),
                        _ => break option,
                    }
                };
                let mut words: Vec<Vec<u8>> = args.into_iter().map(word).collect();
                if words.first().is_some_and(|w| w == b"--") {
                    words.remove(0);
                }
                let shelf = shelf()?;
                if name == PHONE || POWERS.contains(&&name[..]) {
                    // Nothing of it runs here, so there is nothing to follow either.
                    if terminal {
                        pty::own()?;
                    }
                    let words = words.into_iter().map(|w| String::from_utf8_lossy(&w).into_owned()).collect();
                    let result = if name == PHONE {
                        phone::run(&shelf, words)
                    } else {
                        let folder = folder.map(|folder| OsStr::from_bytes(&folder).into());
                        Power::of(&shelf)?.relay(words, name == POWERS[1], folder)
                    };
                    let code = result.unwrap_or_else(|error| {
                        eprintln!("emupilot-space: {error:#}");
                        125
                    });
                    report.inspect(|report| tell(*report, code));
                    return Ok(code);
                }
                let helper = std::env::current_exe()?;
                let mut entry = shelf.entry(&name, user.as_deref(), &helper)?;
                if let Some(folder) = folder {
                    entry.folder = folder;
                }
                let is_new = |v: &Vec<u8>| {
                    !env.iter().any(|new| new.split(|b| *b == b'=').next() == v.split(|b| *b == b'=').next())
                };
                entry.env.retain(is_new);
                entry.env.extend(env);
                let spaces = Box::new(move |name: &str, user: Option<&str>| shelf.entry(name, user, &helper));
                return Tracer::run(Setup { entry, spaces, linger, report, terminal, words });
            }
            other => bail!("There is no command {other}. See help."),
        }
        Ok(0)
    }
}
