//! Programs and files inside a guest.

use std::collections::BTreeMap;
use std::fmt::Write;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail, ensure};
use emupilot_core::agents::Right;
use emupilot_core::base64;
use emupilot_core::catalog::{self, Family};
use emupilot_core::remote::{Command, Reach, Run, RunStatus, join_guest};
use emupilot_core::transfer::Copied;
use emupilot_core::vm::Vm;
use schemars::JsonSchema;
use serde::Deserialize;
use uuid::Uuid;

use super::state::Started;
use super::{Call, Effect, Reply, Tool, shortened, size, tool, when};
use crate::image::{self, Picture};

/// Of each stream of a program.
const MOST_OUTPUT: usize = 30_000;
/// Command lines in Windows end at 32,767 characters, and encoding makes 8 out of 3.
const LONGEST_ENCODED: usize = 11_000;
const MOST_ENTRIES: usize = 1000;
const LARGEST_EDIT: u64 = 16 << 20;
const LARGEST_READ: u64 = 8 << 20;

pub fn tools() -> Vec<Tool> {
    vec![
        tool(
            "run_command",
            "Run a command in the guest",
            "Runs a command line or a whole script in the guest and answers with what it printed and its exit code. \
             That is PowerShell in Windows guests and sh in Linux guests, unless `shell` says otherwise. In Windows it \
             runs as the user who is signed in, on their desktop, or with `system` as the system with all rights; in \
             Linux always as root.\n\
             What takes longer than `wait_seconds` goes on in the background and is followed with \
             background_command. Open programs with windows with Start-Process.",
            Effect::Destroys,
            run_command,
        ),
        tool(
            "background_command",
            "Follow a running command",
            "Reads what a command from run_command has printed since the last time, waits for it, passes input to it or \
             ends it. Without `command` it lists all of them.",
            Effect::Changes,
            background_command,
        ),
        tool(
            "read_file",
            "Read a file in the guest",
            "Reads a file in the guest. Text comes as text, pictures as pictures, and everything else as Base64.",
            Effect::Looks,
            read_file,
        ),
        tool(
            "write_file",
            "Write a file in the guest",
            "Writes a file in the guest, and the folders above it where they are missing. With `replace` it changes \
             one place in a text file and leaves the rest as it is.",
            Effect::Destroys,
            write_file,
        ),
        tool(
            "list_files",
            "List a folder in the guest",
            "Lists files and folders in the guest with sizes and times.",
            Effect::Looks,
            list_files,
        ),
        tool(
            "copy_files",
            "Copy files between this computer and the guest",
            "Copies a file, or a folder with everything in it, from this computer into the guest or the other way \
             round. Existing files are replaced, and folders are merged. Files keep their time, and one that could not \
             be copied completely is not left behind. The user is asked about folders of this computer that were not \
             allowed before.",
            Effect::Destroys,
            copy_files,
        ),
    ]
}

fn is_windows(vm: &Vm) -> bool {
    let config = vm.status().config;
    catalog::guest(&config.guest, config.arch).family == Family::Windows
}

/// QEMU's guest agent belongs to root and does not know about `~`.
fn guest_path(vm: &Vm, path: &str) -> Result<String> {
    let path = path.trim();
    if vm.reach()? == Reach::Agent
        && let Some(rest) = path.strip_prefix('~')
        && (rest.is_empty() || rest.starts_with('/'))
    {
        return Ok(format!("/root{rest}"));
    }
    Ok(path.to_owned())
}

// ---- Programs ------------------------------------------------------------------------------------------

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct RunCommand {
    /// Name or id of the virtual machine. Not needed while only one is running.
    vm: Option<String>,
    /// The command line or script.
    command: String,
    /// What understands the command. `none` starts a program in Windows directly, with its arguments as they are.
    #[serde(default)]
    shell: Shell,
    /// Folder to work in. The home folder when left out.
    folder: Option<String>,
    /// Variables for the environment.
    #[serde(default)]
    environment: BTreeMap<String, String>,
    /// Text for its standard input.
    input: Option<String>,
    /// For Windows: with all rights, but without a desktop.
    #[serde(default)]
    system: bool,
    /// How long to wait for the end, at most 600.
    #[serde(default = "forty_five")]
    wait_seconds: u32,
    /// Answers at once, and leaves the standard input open for background_command.
    #[serde(default)]
    background: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Default, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
enum Shell {
    #[default]
    Auto,
    Powershell,
    Cmd,
    Sh,
    None,
}

fn forty_five() -> u32 {
    45
}

fn run_command(call: &Call, input: RunCommand) -> Result<Reply> {
    let vm = call.enter(input.vm.as_deref())?;
    let first = input.command.trim().lines().next().unwrap_or_default();
    ensure!(!first.is_empty(), "`command` is empty.");
    call.host().notice(&call.caller, &vm, &format!("Running {}", shortened(first, 100)), true)?;
    let reach = vm.reach()?;
    let line = match (is_windows(&vm), input.shell) {
        (true, Shell::Auto | Shell::Powershell) => powershell(&vm, &input.command, input.system)?,
        (true, Shell::Cmd) => {
            ensure!(!input.command.trim().contains('\n'), "cmd takes one line. Use powershell for scripts.");
            format!("cmd.exe /d /s /c \"{}\"", input.command.trim())
        }
        (true, Shell::None) => input.command.trim().to_owned(),
        (true, Shell::Sh) => bail!("This guest is Windows. It has powershell and cmd."),
        (false, Shell::Auto | Shell::Sh) => input.command.clone(),
        (false, _) => bail!("This guest has sh. Leave out `shell`, and call other shells in the command."),
    };
    let command = Command {
        line,
        folder: input.folder.as_deref().map(|f| guest_path(&vm, f)).transpose()?,
        environment: input.environment.into_iter().collect(),
        system: input.system,
        input: input.input.map(String::into_bytes),
        keep_input: input.background && reach == Reach::Tools,
    };
    let run = vm.run_in_guest(&command)?;
    let patience = Duration::from_secs(if input.background { 0 } else { input.wait_seconds.min(600) as u64 });
    // Enough to hear that it does not exist.
    let status = run.wait(patience.clamp(Duration::from_millis(300), Duration::from_secs(1)), |_| false);
    if !status.is_over()
        && !patience.is_zero()
        && let Err(cancelled) = call.until(patience, || Ok(run.status().is_over().then_some(())))
    {
        let _ = run.stop();
        return Err(cancelled);
    }
    // The initial answer must survive even if this command alone exceeds the history budget.
    let (id, started) = call.server.state.keep(vm, run, first);
    let status = started.run.status();
    let mut text = printed(&started);
    text += &describe(id, &status);
    if !status.is_over() && reach == Reach::Agent {
        text += "\nThis guest hands over the output when the command has ended.";
    }
    Ok(Reply::text(text))
}

/// A command line that runs a script in the PowerShell every Windows has.
fn powershell(vm: &Vm, script: &str, system: bool) -> Result<String> {
    let script = complete(script);
    if script.encode_utf16().count() <= LONGEST_ENCODED {
        return Ok(encoded(&script));
    }
    let name = format!("emupilot-{}.ps1", Uuid::new_v4().simple());
    // The mark tells PowerShell that this is UTF-8.
    let content = format!("\u{feff}{script}");
    vm.write_guest_file(system, &format!("%TEMP%\\{name}"), &mut content.as_bytes(), false)?;
    let name = format!("\"$env:TEMP\\{name}\"");
    Ok(encoded(&format!("& {name}; $code = $LASTEXITCODE; Remove-Item {name}; exit $code")))
}

/// There is an option for this, but with it PowerShell writes errors as XML.
fn encoded(script: &str) -> String {
    let bytes: Vec<u8> = script.encode_utf16().flat_map(u16::to_le_bytes).collect();
    let text = format!("[Text.Encoding]::Unicode.GetString([Convert]::FromBase64String('{}'))", base64::encode(&bytes));
    let options = "-NoLogo -NoProfile -NonInteractive -ExecutionPolicy Bypass";
    format!("powershell.exe {options} -Command \"Invoke-Expression ({text})\"")
}

/// Has a script print UTF-8 and no progress bars, and end with the exit code of what it did last.
fn complete(script: &str) -> String {
    format!(
        "$ProgressPreference = 'SilentlyContinue'; \
         try {{ [Console]::OutputEncoding = $OutputEncoding = New-Object Text.UTF8Encoding $false }} catch {{}}\n\
         {}\n\
         if ($?) {{ exit 0 }} elseif ($LASTEXITCODE) {{ exit $LASTEXITCODE }} else {{ exit 1 }}",
        script.trim_end()
    )
}

/// What a program has printed since the last time.
fn printed(started: &Started) -> String {
    let mut read = started.read.lock().unwrap();
    let mut text = String::new();
    for (error, since) in [false, true].into_iter().zip(read.iter_mut()) {
        let part = started.run.output(error, *since);
        *since = part.next;
        if error && !part.text.trim().is_empty() {
            text += "[errors]\n";
        }
        if part.lost > 0 {
            let _ = writeln!(text, "[{} before this were not kept]", size(part.lost));
        }
        let part = part.text.replace("\r\n", "\n");
        if !part.trim().is_empty() {
            text += shortened(part.trim_end(), MOST_OUTPUT).trim_start_matches('\n');
            text.push('\n');
        }
    }
    text
}

fn describe(id: u32, status: &RunStatus) -> String {
    let took = status.took.as_secs_f32();
    match status {
        RunStatus { problem: Some(problem), .. } => format!("[{problem}]"),
        RunStatus { code: Some(code), .. } => format!("[exit code {code} after {took:.1} seconds]"),
        _ => format!("[still running after {took:.1} seconds, as command {id}. Follow it with background_command]"),
    }
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct BackgroundCommand {
    /// Number of the command from run_command. Lists all commands when left out.
    command: Option<u32>,
    /// What to do.
    #[serde(default)]
    action: Follow,
    /// For write: text for its standard input. A line needs a line break at its end.
    input: Option<String>,
    /// For write: nothing more will follow.
    #[serde(default)]
    end_input: bool,
    /// How long to wait for its end, or for `until`, at most 600.
    #[serde(default)]
    wait_seconds: u32,
    /// Text to wait for in what it prints from now on.
    until: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Default, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
enum Follow {
    #[default]
    Read,
    Write,
    Stop,
}

fn background_command(call: &Call, input: BackgroundCommand) -> Result<Reply> {
    let state = &call.server.state;
    let Some(id) = input.command else {
        ensure!(input.action == Follow::Read, "Say which `command`.");
        let mine = |vm: &Arc<Vm>| call.host().allow(&call.caller, &Right::Operate(vm.id)).is_ok();
        let mut allowed = BTreeMap::new();
        let mut lines = Vec::new();
        for (id, started) in state.runs() {
            if *allowed.entry(started.vm.id).or_insert_with(|| mine(&started.vm)) {
                let status = started.run.status();
                let state = match status.is_over() {
                    true => describe(id, &status),
                    false => format!("[running for {:.0} seconds]", status.took.as_secs_f32()),
                };
                lines.push(format!("{id}: {} in '{}' {state}", started.label, started.vm.name()));
            }
        }
        return Ok(Reply::text(if lines.is_empty() { "No command was started yet.".into() } else { lines.join("\n") }));
    };
    let started = state.run(id)?;
    let acts = input.action != Follow::Read;
    call.host().allow(&call.caller, &Right::Operate(started.vm.id))?;
    call.host().notice(&call.caller, &started.vm, &format!("Following command {id}"), acts)?;
    let since = *started.read.lock().unwrap();
    match input.action {
        Follow::Read => {}
        Follow::Write => started.run.send(input.input.unwrap_or_default().as_bytes(), input.end_input)?,
        Follow::Stop => started.run.stop()?,
    }
    let patience = match input.action {
        Follow::Stop => Duration::from_secs(5),
        // Most answers come at once.
        Follow::Write if input.wait_seconds == 0 => Duration::from_millis(500),
        _ => Duration::from_secs(input.wait_seconds.min(600) as u64),
    };
    let until = input.until.filter(|u| !u.is_empty());
    let has_come = |run: &Run| {
        let new = |error: bool| run.output(error, since[error as usize]).text;
        until.as_deref().is_some_and(|u| new(false).contains(u) || new(true).contains(u))
    };
    call.until(patience, || Ok((started.run.status().is_over() || has_come(&started.run)).then_some(())))?;
    Ok(Reply::text(printed(&started) + &describe(id, &started.run.status())))
}

// ---- Files ---------------------------------------------------------------------------------------------

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct ReadFile {
    /// Name or id of the virtual machine. Not needed while only one is running.
    vm: Option<String>,
    /// Full path in the guest. Can begin with `~`, and in Windows contain variables such as `%TEMP%`.
    path: String,
    /// Where to begin, in bytes. Negative numbers count from the end.
    #[serde(default)]
    offset: i64,
    /// How many bytes at most.
    #[serde(default = "hundred_thousand")]
    length: u64,
    /// How to return it.
    #[serde(default, rename = "as")]
    form: Form,
    /// For Windows: with all rights instead of those of the user who is signed in.
    #[serde(default)]
    system: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Default, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
enum Form {
    #[default]
    Auto,
    Text,
    Base64,
}

fn hundred_thousand() -> u64 {
    100_000
}

fn read_file(call: &Call, input: ReadFile) -> Result<Reply> {
    let vm = call.enter(input.vm.as_deref())?;
    call.host().notice(&call.caller, &vm, &format!("Reading {}", input.path), false)?;
    let path = guest_path(&vm, &input.path)?;
    let entry = vm.look_at_file(input.system, &path)?;
    ensure!(!entry.folder, "'{path}' is a folder. Use list_files.");
    let offset = match input.offset {
        from_start @ 0.. => (from_start as u64).min(entry.size),
        from_end => entry.size.saturating_sub(from_end.unsigned_abs()),
    };
    let start = vm.read_guest_file(input.system, &path, 0, 16)?;
    if input.form == Form::Auto
        && let Some(mime) = picture_type(&start)
        && entry.size <= LARGEST_READ
    {
        let bytes = vm.read_guest_file(input.system, &path, 0, entry.size)?;
        let about = format!("{path}, {}.", size(entry.size));
        // Only for this kind a smaller one can be made here.
        let small = (mime == "image/png").then(|| Picture::from_png(&bytes)).transpose()?;
        let bytes = match small {
            Some(shot) => {
                let picture = shot.picture;
                let (w, h) = image::fit(picture.width, picture.height);
                picture.shrunk_to(w, h).png()?
            }
            None => bytes,
        };
        return Reply::text(about).and_image(call, mime, &bytes);
    }
    let bytes = vm.read_guest_file(input.system, &path, offset, input.length.clamp(1, LARGEST_READ))?;
    let end = offset + bytes.len() as u64;
    let text = match input.form {
        Form::Base64 => None,
        form => Encoding::of(&start).read(&bytes, form == Form::Text),
    };
    // What has not been written yet has no size in some folders of Linux.
    let more = end < entry.size;
    let mut about = match (offset, more) {
        (0, false) => size(bytes.len() as u64),
        _ => format!("Bytes {offset} to {end} of {}", entry.size),
    };
    if more {
        let _ = write!(about, ", continue with offset {end}");
    }
    if text.is_none() {
        about += ", Base64";
    }
    Ok(Reply::text(text.unwrap_or_else(|| base64::encode(&bytes))).and_text(format!("[{about}]")))
}

fn picture_type(start: &[u8]) -> Option<&'static str> {
    match start {
        [0x89, b'P', b'N', b'G', ..] => Some("image/png"),
        [0xFF, 0xD8, 0xFF, ..] => Some("image/jpeg"),
        [b'G', b'I', b'F', b'8', ..] => Some("image/gif"),
        [b'R', b'I', b'F', b'F', _, _, _, _, b'W', b'E', b'B', b'P', ..] => Some("image/webp"),
        _ => None,
    }
}

/// How a text file is written, as far as its first bytes say.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Encoding {
    Utf8,
    Utf8Marked,
    Utf16,
}

impl Encoding {
    fn of(start: &[u8]) -> Self {
        match start {
            [0xEF, 0xBB, 0xBF, ..] => Self::Utf8Marked,
            [0xFF, 0xFE, ..] => Self::Utf16,
            _ => Self::Utf8,
        }
    }

    /// Nothing if this is no text, unless it `must` be.
    fn read(self, bytes: &[u8], must: bool) -> Option<String> {
        let text = match self {
            Self::Utf16 => {
                let units: Vec<u16> = bytes.as_chunks::<2>().0.iter().map(|c| u16::from_le_bytes(*c)).collect();
                String::from_utf16_lossy(&units)
            }
            _ if must => String::from_utf8_lossy(bytes).into_owned(),
            _ => {
                // The part that was read can begin and end within a character.
                let start = bytes.iter().take(3).take_while(|b| **b & 0xC0 == 0x80).count();
                match std::str::from_utf8(&bytes[start..]) {
                    Ok(text) => text.to_owned(),
                    Err(e) if e.error_len().is_none() => {
                        String::from_utf8_lossy(&bytes[start..start + e.valid_up_to()]).into_owned()
                    }
                    Err(_) => return None,
                }
            }
        };
        let text = text.trim_start_matches('\u{feff}').to_owned();
        (must || !text.contains('\0')).then_some(text)
    }

    fn write(self, text: &str) -> Vec<u8> {
        match self {
            Self::Utf8 => text.into(),
            Self::Utf8Marked => format!("\u{feff}{text}").into(),
            Self::Utf16 => std::iter::once(0xFEFF).chain(text.encode_utf16()).flat_map(u16::to_le_bytes).collect(),
        }
    }
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct WriteFile {
    /// Name or id of the virtual machine. Not needed while only one is running.
    vm: Option<String>,
    /// Full path in the guest. Can begin with `~`, and in Windows contain variables such as `%TEMP%`.
    path: String,
    /// What to write.
    content: String,
    /// Whether `content` is Base64 of the bytes to write.
    #[serde(default)]
    base64: bool,
    /// Adds to the end of the file instead of replacing it.
    #[serde(default)]
    append: bool,
    /// Text that is in the file exactly once, to be replaced with `content`.
    replace: Option<String>,
    /// For Windows: with all rights instead of those of the user who is signed in.
    #[serde(default)]
    system: bool,
}

fn write_file(call: &Call, input: WriteFile) -> Result<Reply> {
    let vm = call.enter(input.vm.as_deref())?;
    call.host().notice(&call.caller, &vm, &format!("Writing {}", input.path), true)?;
    let path = guest_path(&vm, &input.path)?;
    ensure!(!path.is_empty(), "`path` is empty.");
    let mut content = match input.base64 {
        true => base64::decode(&input.content).context("`content` is not Base64.")?,
        false => input.content.into_bytes(),
    };
    if let Some(old) = input.replace {
        ensure!(!input.append && !input.base64, "`replace` only goes with text.");
        let entry = vm.look_at_file(input.system, &path)?;
        ensure!(entry.size <= LARGEST_EDIT, "'{path}' is too large to be changed this way.");
        let bytes = vm.read_guest_file(input.system, &path, 0, entry.size)?;
        let encoding = Encoding::of(&bytes);
        let whole = encoding.read(&bytes, false).with_context(|| format!("'{path}' is not a text file."))?;
        content = encoding.write(&replaced(&whole, &old, &String::from_utf8(content).unwrap_or_default())?);
    }
    let bytes = vm.write_guest_file(input.system, &path, &mut content.as_slice(), input.append)?;
    Ok(Reply::text(format!("{} written to {path}.", size(bytes))))
}

/// Changes one place. The line breaks of the file count, not those of the agent.
fn replaced(whole: &str, old: &str, new: &str) -> Result<String> {
    ensure!(!old.is_empty(), "`replace` is empty.");
    let breaks = |text: &str| text.replace("\r\n", "\n").replace('\n', "\r\n");
    let (old, new) = match whole.contains("\r\n") {
        true => (breaks(old), breaks(new)),
        false => (old.to_owned(), new.to_owned()),
    };
    match whole.matches(&old).count() {
        1 => Ok(whole.replacen(&old, &new, 1)),
        0 => bail!("The text in `replace` is not in the file."),
        n => bail!("The text in `replace` is in the file {n} times. Give more of what is around it."),
    }
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct ListFiles {
    /// Name or id of the virtual machine. Not needed while only one is running.
    vm: Option<String>,
    /// Full path in the guest. `~` is the home folder, and in Windows an empty path lists the drives.
    path: String,
    /// How many levels of folders to list.
    #[serde(default = "one")]
    depth: u32,
    /// For Windows: with all rights instead of those of the user who is signed in.
    #[serde(default)]
    system: bool,
}

fn one() -> u32 {
    1
}

fn list_files(call: &Call, input: ListFiles) -> Result<Reply> {
    let vm = call.enter(input.vm.as_deref())?;
    call.host().notice(&call.caller, &vm, &format!("Listing {}", input.path), false)?;
    let path = guest_path(&vm, &input.path)?;
    let mut lines = Vec::new();
    list_into(call, &vm, &input, &path, 0, &mut lines)?;
    let cut = lines.len() >= MOST_ENTRIES;
    if lines.is_empty() {
        return Ok(Reply::text("This folder is empty."));
    }
    let mut text = lines.join("\n");
    if cut {
        text += "\n[There is more.]";
    }
    Ok(Reply::text(text))
}

fn list_into(call: &Call, vm: &Vm, input: &ListFiles, path: &str, level: usize, lines: &mut Vec<String>) -> Result<()> {
    call.is_wanted()?;
    for entry in vm.list_guest_folder(input.system, path)? {
        if lines.len() >= MOST_ENTRIES {
            return Ok(());
        }
        let indent = "  ".repeat(level);
        if !entry.folder {
            let time = time::OffsetDateTime::from_unix_timestamp(entry.modified).map(when).unwrap_or_default();
            lines.push(format!("{indent}{}  {}  {time}", entry.name, size(entry.size)));
            continue;
        }
        lines.push(format!("{indent}{}/", entry.name.trim_end_matches('\\')));
        if level + 1 < input.depth.min(8) as usize {
            let below = if path.is_empty() { entry.name.clone() } else { join_guest(path, &entry.name) };
            // Some folders are closed to everybody.
            if let Err(e) = list_into(call, vm, input, &below, level + 1, lines) {
                call.is_wanted()?;
                lines.push(format!("{indent}  [{e:#}]"));
            }
        }
    }
    Ok(())
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct CopyFiles {
    /// Name or id of the virtual machine. Not needed while only one is running.
    vm: Option<String>,
    /// Which way.
    direction: Way,
    /// Full path on this computer.
    host_path: String,
    /// Full path in the guest. In both paths, a folder that exists or a path that ends with a separator stands for a
    /// place in that folder.
    guest_path: String,
    /// For Windows: with all rights instead of those of the user who is signed in.
    #[serde(default)]
    system: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
enum Way {
    ToGuest,
    FromGuest,
}

fn copy_files(call: &Call, input: CopyFiles) -> Result<Reply> {
    let vm = call.enter(input.vm.as_deref())?;
    let in_guest = guest_path(&vm, &input.guest_path)?;
    ensure!(!in_guest.is_empty(), "`guest_path` is empty.");
    let told = Mutex::new(Instant::now());
    let watch = |copied: &Copied| {
        call.is_wanted()?;
        let mut told = told.lock().unwrap();
        if told.elapsed() > Duration::from_secs(2) {
            *told = Instant::now();
            call.tell(&progress(copied));
        }
        Ok(())
    };
    let is_place = |path: &str| path.ends_with(['/', '\\']);
    let (copied, to) = match input.direction {
        Way::ToGuest => {
            let from = call.local(&input.host_path, false)?;
            ensure!(from.exists(), "'{}' does not exist on this computer.", from.display());
            call.host().notice(&call.caller, &vm, &format!("Copying {} into it", from.display()), true)?;
            let name = from.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            let inside = is_place(&in_guest) || vm.look_at_file(input.system, &in_guest).is_ok_and(|e| e.folder);
            let to = if inside && !name.is_empty() { join_guest(&in_guest, &name) } else { in_guest };
            (vm.copy_into_guest(input.system, &from, &to, &watch)?, to)
        }
        Way::FromGuest => {
            let source = in_guest.trim_end_matches(['/', '\\']);
            let name = source.rsplit(['/', '\\']).next().unwrap_or_default();
            let mut to = call.local(&input.host_path, true)?;
            call.host().notice(&call.caller, &vm, &format!("Copying {in_guest} out of it"), false)?;
            if is_place(&input.host_path) || to.is_dir() {
                ensure!(emupilot_core::shares::is_plain_name(name), "Name the file on this computer in `host_path`.");
                to.push(name);
            }
            (vm.copy_from_guest(input.system, &in_guest, &to, &watch)?, to.display().to_string())
        }
    };
    let what = if copied.files == 1 { "1 file".into() } else { format!("{} files", copied.files) };
    Ok(Reply::text(format!("{what} with {} copied to {to}.", size(copied.bytes))))
}

fn progress(copied: &Copied) -> String {
    match copied.total_files {
        0 => "Looking at what there is to copy".into(),
        total => format!(
            "{:.0}%, {} of {}, file {} of {total}: {}",
            copied.percent(),
            size(copied.bytes),
            size(copied.total_bytes),
            (copied.files + 1).min(total),
            copied.name
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_long_copy_says_how_far_it_is() {
        assert_eq!(progress(&Copied::default()), "Looking at what there is to copy");
        let copied = Copied { files: 1, bytes: 512 << 10, total_files: 3, total_bytes: 2 << 20, name: "b.iso".into() };
        assert_eq!(progress(&copied), "25%, 512 KB of 2.0 MB, file 2 of 3: b.iso");
    }

    #[test]
    fn text_files_keep_their_encoding() {
        for encoding in [Encoding::Utf8, Encoding::Utf8Marked, Encoding::Utf16] {
            let bytes = encoding.write("Grüße\r\n");
            assert_eq!(Encoding::of(&bytes), encoding);
            assert_eq!(encoding.read(&bytes, false).unwrap(), "Grüße\r\n");
        }
        // Parts of characters at both ends.
        let bytes = "äbcü".as_bytes();
        assert_eq!(Encoding::Utf8.read(&bytes[1..bytes.len() - 1], false).unwrap(), "bc");
        assert_eq!(Encoding::Utf8.read(&[0x41, 0xFF, 0x42], false), None);
        assert_eq!(Encoding::Utf8.read(&[0x41, 0, 0x42], false), None);
        assert_eq!(Encoding::Utf8.read(&[0x41, 0xFF], true).unwrap(), "A\u{fffd}");
    }

    #[test]
    fn one_place_is_replaced() {
        assert_eq!(replaced("a\r\nb\r\nc", "a\nb", "x\ny").unwrap(), "x\r\ny\r\nc");
        assert_eq!(replaced("a\nb", "b", "$1").unwrap(), "a\n$1");
        assert!(replaced("aa", "a", "b").unwrap_err().to_string().contains("2 times"));
        assert!(replaced("aa", "c", "b").is_err() && replaced("aa", "", "b").is_err());
    }

    /// Uses the PowerShell of this computer, which is the same as the one in guests.
    #[cfg(windows)]
    #[test]
    fn powershell_scripts_end_with_the_right_code() {
        use std::os::windows::process::CommandExt;
        use std::process::Stdio;
        let run = |script: &str| {
            let line = encoded(&complete(script));
            let mut command = std::process::Command::new("powershell.exe");
            command.raw_arg(line.split_once(' ').unwrap().1).stdin(Stdio::piped());
            let mut child = command.stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap();
            // It must not wait for input that nobody has asked for.
            let _input = child.stdin.take();
            let output = child.wait_with_output().unwrap();
            let text = |bytes| String::from_utf8(bytes).unwrap().trim().to_owned();
            (output.status.code().unwrap(), text(output.stdout), text(output.stderr))
        };
        assert_eq!(run("'Grüße 日本'"), (0, "Grüße 日本".into(), String::new()));
        assert_eq!(run("cmd /c 'echo hi & exit 7'"), (7, "hi".into(), String::new()));
        assert_eq!(run("cmd /c exit 7\n'fine' # really"), (0, "fine".into(), String::new()));
        let (code, _, errors) = run("Get-Item C:\\missing.txt");
        assert!(code == 1 && errors.contains("missing.txt") && !errors.contains("CLIXML"), "{code} {errors}");
        let (code, _, errors) = run("throw 'broken'");
        assert!(code == 1 && errors.contains("broken") && !errors.contains("CLIXML"), "{code} {errors}");
    }
}
