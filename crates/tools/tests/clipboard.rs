//! Copies files to and from the real program through a real clipboard, but not the one of whoever runs this: every
//! window station has its own.

use std::fs;
use std::io::{BufReader, Write};
use std::path::PathBuf;
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{Receiver, channel};
use std::time::{Duration, Instant};

use emupilot_tools_proto::copied::{CopiedFile, CopiedFiles, gather};
use emupilot_tools_proto::{
    Answer, Ask, ClipboardKind, FileError, GuestMessage, HostMessage, disk, read_frame, write_frame,
};
use emupilot_winkit::clipboard::{self, Content};
use emupilot_winkit::promise::taking;
use windows::Win32::Foundation::{E_ACCESSDENIED, HWND};
use windows::Win32::System::Ole::OleInitialize;
use windows::Win32::System::StationsAndDesktops::*;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{PCWSTR, w};

const PATIENCE: Duration = Duration::from_secs(30);

/// A clipboard of our own, which programs started from here share, and a window that can own what is in it.
fn private_clipboard() -> HWND {
    const GENERIC_ALL: u32 = 0x1000_0000;
    unsafe {
        let station = CreateWindowStationW(PCWSTR::null(), 0, GENERIC_ALL, None).unwrap();
        SetProcessWindowStation(station).unwrap();
        let desktop = CreateDesktopW(w!("Default"), None, None, DESKTOP_CONTROL_FLAGS(0), GENERIC_ALL, None).unwrap();
        SetThreadDesktop(desktop).unwrap();
        OleInitialize(None).unwrap();
        CreateWindowExW(Default::default(), w!("Static"), None, WS_POPUP, 0, 0, 0, 0, None, None, None, None).unwrap()
    }
}

struct Guest {
    child: Child,
    input: ChildStdin,
    messages: Receiver<(GuestMessage, Vec<u8>)>,
}

impl Guest {
    fn start() -> Self {
        let mut command = Command::new(env!("CARGO_BIN_EXE_emupilot-tools"));
        let mut child = command.arg("session").stdin(Stdio::piped()).stdout(Stdio::piped()).spawn().unwrap();
        let input = child.stdin.take().unwrap();
        let mut output = BufReader::new(child.stdout.take().unwrap());
        let (send, messages) = channel();
        std::thread::spawn(move || {
            while let Ok(frame) = read_frame::<GuestMessage>(&mut output) {
                let _ = send.send(frame);
            }
        });
        let mut guest = Self { child, input, messages };
        // From here on it notices what is copied.
        guest.ask(Ask::Windows).unwrap();
        guest
    }

    fn tell(&mut self, message: &HostMessage, payload: &[u8]) {
        write_frame(&mut self.input, message, payload).unwrap();
        self.input.flush().unwrap();
    }

    fn ask(&mut self, what: Ask) -> Result<(Answer, Vec<u8>), String> {
        self.tell(&HostMessage::Ask { request: 1, system: false, what }, &[]);
        loop {
            if let (GuestMessage::Answer { result, .. }, payload) = self.messages.recv_timeout(PATIENCE).unwrap() {
                return result.map(|answer| (answer, payload));
            }
        }
    }
}

impl Drop for Guest {
    fn drop(&mut self) {
        let _ = self.child.kill();
    }
}

fn names(payload: &[u8]) -> Vec<String> {
    CopiedFiles::parse(payload).unwrap().files.into_iter().map(|f| f.name).collect()
}

#[test]
fn files_are_copied_and_pasted_both_ways() {
    let owner = private_clipboard();
    let denied = clipboard::write(owner, &Content::Text("free?".into())).err();
    if denied.is_some_and(|e| e.code() == E_ACCESSDENIED) && std::env::var_os("CI").is_none() {
        eprintln!("NOT TESTED: Windows gives nobody the clipboard while the computer is locked.");
        return;
    }
    let root = std::env::temp_dir().join(format!("ftt-clipboard-{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(root.join("folder/inner")).unwrap();
    let big: Vec<u8> = (0..3_000_000u32).map(|i| (i * 7) as u8).collect();
    fs::write(root.join("folder/inner/big.bin"), &big).unwrap();
    fs::write(root.join("Grüße.txt"), "hello").unwrap();
    fs::write(root.join("empty"), "").unwrap();
    let mut guest = Guest::start();

    // Out of the guest: whoever pastes elsewhere learns where to read the files.
    let copied = vec![root.join("folder"), root.join("Grüße.txt")];
    clipboard::write(owner, &Content::Files(copied.clone())).unwrap();
    let payload = loop {
        if let (GuestMessage::Clipboard { kind }, payload) = guest.messages.recv_timeout(PATIENCE).unwrap() {
            assert_eq!(kind, ClipboardKind::Files);
            break payload;
        }
    };
    assert_eq!(names(&payload), ["folder", "folder/inner", "folder/inner/big.bin", "Grüße.txt"]);
    let list = CopiedFiles::parse(&payload).unwrap();
    assert_eq!(PathBuf::from(&list.files[2].path), root.join("folder").join("inner").join("big.bin"));

    // Somebody outside asks. Hosts that do not know about files hear of nothing.
    let (answer, payload) = guest.ask(Ask::Clipboard { files: true }).unwrap();
    assert_eq!(answer, Answer::Clipboard { kind: Some(ClipboardKind::Files) });
    assert_eq!(names(&payload).len(), 4);
    let (answer, _) = guest.ask(Ask::Clipboard { files: false }).unwrap();
    assert_eq!(answer, Answer::Clipboard { kind: None });

    // Somebody outside copies.
    let wanted = root.join("empty").to_string_lossy().into_owned();
    assert_eq!(guest.ask(Ask::CopyFiles { paths: vec![wanted] }).unwrap().0, Answer::Done);
    assert_eq!(clipboard::read(owner), Some(Content::Files(vec![root.join("empty")])));
    assert!(guest.ask(Ask::CopyFiles { paths: vec![r"C:\missing\file".into()] }).is_err());
    assert_eq!(clipboard::read(owner), Some(Content::Files(vec![root.join("empty")])));
    assert!(matches!(guest.ask(Ask::Desktop).unwrap().0, Answer::Folder { path } if !path.is_empty()));

    // Into the guest: the list comes first, and the contents when they are pasted.
    let mut files: Vec<CopiedFile> = gather(&copied).unwrap();
    let sources: Vec<String> = files.iter_mut().map(|f| std::mem::take(&mut f.path)).collect();
    let offer = CopiedFiles { offer: 77, files };
    guest.tell(&HostMessage::Clipboard { kind: ClipboardKind::Files }, &serde_json::to_vec(&offer).unwrap());
    let start = Instant::now();
    let (object, promised) = loop {
        if let Some(found) = taking::list() {
            break found;
        }
        assert!(start.elapsed() < PATIENCE, "nothing was offered");
        std::thread::sleep(Duration::from_millis(30));
    };
    let short: Vec<_> = promised.iter().map(|f| (f.name.as_str(), f.folder, f.size, f.modified)).collect();
    let expected: Vec<_> = offer.files.iter().map(|f| (f.name.as_str(), f.folder, f.size, f.modified)).collect();
    assert_eq!(short, expected);

    std::thread::scope(|scope| {
        let guest = &mut guest;
        scope.spawn(move || {
            while let Ok((message, _)) = guest.messages.recv_timeout(Duration::from_secs(3)) {
                let GuestMessage::ClipboardFile { request, offer, file, offset, length } = message else { continue };
                assert_eq!(offer, 77);
                let source = PathBuf::from(&sources[file as usize]);
                // The last file has been deleted on the host in the meantime.
                let (result, payload) = match file {
                    3 => (Err(FileError::NotFound), Vec::new()),
                    _ => (Ok(()), disk::read(&source, offset, length).unwrap()),
                };
                guest.tell(&HostMessage::ClipboardFile { request, result }, &payload);
            }
        });
        let started = Instant::now();
        assert!(taking::contents(&object, 2).unwrap() == big);
        println!("{} bytes pasted in {:?}", big.len(), started.elapsed());
        assert!(taking::contents(&object, 3).is_err());
    });
    // Looking at what the host has offered does not send it back.
    assert!(guest.messages.try_iter().all(|(m, _)| !matches!(m, GuestMessage::Clipboard { .. })));

    // Files from outside give way to whatever is copied next.
    clipboard::write(owner, &Content::Text("next".into())).unwrap();
    assert!(taking::list().is_none());
    drop(guest);
    let _ = fs::remove_dir_all(root);
}
