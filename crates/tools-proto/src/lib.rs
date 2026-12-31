//! Messages between the host application and EmuPilot Tools inside a guest.
//!
//! Frame: marker, `u32` little-endian header length, `u32` little-endian payload length, JSON header, raw
//! payload. The payload carries bulk data (clipboard text, images, file contents) without base64 overhead.
//!
//! The port outlives both programs, and neither end is told reliably when the other one starts over. The
//! marker lets a reader that joins in the middle of a frame find the next one.
//!
//! Both ends treat the other as untrusted. A compromised guest must not be able to exhaust host memory,
//! hence the size limits, and unknown messages are ignored so either side can be updated first.

pub mod copied;
pub mod disk;

use std::io::{self, Read, Write};

use serde::{Deserialize, Serialize};

pub const PORT_NAME: &str = "com.forresttechnologies.tools.0";
pub const PROTOCOL: u32 = 1;

const MARKER: [u8; 4] = [0xF1, b'F', b'T', b'V'];

pub const MAX_HEADER: u32 = 1 << 20;
pub const MAX_PAYLOAD: u32 = 64 << 20;
/// Size of one [`HostMessage::FileData`] payload.
pub const FILE_CHUNK: usize = 256 << 10;
/// Seamless gives up on guests that report more windows than this.
pub const MAX_WINDOWS: usize = 512;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct Rect {
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
}

/// One top-level guest window, in guest screen pixels. Lists run from topmost to bottommost.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GuestWindow {
    pub id: u64,
    pub title: String,
    pub rect: Rect,
    /// Menus, tooltips and other windows that should not get a taskbar button.
    pub popup: bool,
    pub minimized: bool,
    pub maximized: bool,
    pub resizable: bool,
    /// Window that owns this one, or 0.
    pub owner: u64,
    /// Changes when the icon does; fetch it with [`HostMessage::GetIcon`].
    pub icon: u64,
    /// Program that owns the window, so windows of one program share a taskbar button.
    #[serde(default)]
    pub app: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ClipboardKind {
    /// Payload is UTF-8 with `\n` line endings.
    Text,
    /// Payload is a PNG file.
    Image,
    /// Payload is a JSON [`copied::CopiedFiles`]. Only the list travels; contents follow when somebody pastes.
    ///
    /// Versions that do not know this kind skip the whole message, and keep what they have.
    Files,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WindowAction {
    Activate,
    Close,
    Minimize,
    Maximize,
    Restore,
}

/// What a guest asks of the shared folders. Paths use `/` and start with the name of a folder. The empty path
/// stands for the list of folders.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum FileCall {
    List {
        path: String,
    },
    Look {
        path: String,
    },
    /// At most [`FILE_CHUNK`] bytes; fewer at the end of the file.
    Read {
        path: String,
        offset: u64,
        length: u32,
    },
    /// The payload goes into a file that exists.
    Write {
        path: String,
        offset: u64,
    },
    /// Makes an empty file, or empties one.
    Create {
        path: String,
    },
    MakeFolder {
        path: String,
    },
    /// Folders go with everything in them.
    Remove {
        path: String,
    },
    Move {
        from: String,
        to: String,
        replace: bool,
    },
    /// Of a folder, only the folder itself.
    Copy {
        from: String,
        to: String,
        replace: bool,
    },
    /// Seconds since the Unix epoch.
    SetTimes {
        path: String,
        created: Option<i64>,
        modified: Option<i64>,
    },
    Space {
        path: String,
    },
    #[serde(other)]
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "reply", rename_all = "snake_case")]
pub enum FileReply {
    Done,
    /// The payload is a JSON list of [`FileEntry`].
    Entries,
    Entry {
        entry: FileEntry,
    },
    /// The payload is what was read.
    Data,
    Space {
        free: u64,
        total: u64,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileEntry {
    pub name: String,
    pub folder: bool,
    pub size: u64,
    /// Seconds since the Unix epoch.
    pub modified: i64,
    pub created: i64,
    pub read_only: bool,
    pub hidden: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FileError {
    NotFound,
    /// The host's user may not do this, or the folder is shared for reading only.
    Denied,
    Exists,
    InUse,
    Full,
    #[serde(other)]
    Other,
}

/// A Start menu entry offered by the Seamless launcher.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GuestApp {
    pub name: String,
    pub folder: String,
    pub path: String,
}

/// Stands for the taskbar and the desktop where a window is expected.
pub const TASKBAR: u64 = 3;

/// Remote control: what somebody outside the guest wants done or known. Every question gets one answer.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "ask", rename_all = "snake_case")]
pub enum Ask {
    /// Starts a program. Its output follows as [`GuestMessage::RunOutput`] until [`GuestMessage::RunEnded`].
    Run {
        /// Windows command line, starting with the program.
        command: String,
        #[serde(default)]
        folder: Option<String>,
        #[serde(default)]
        environment: Vec<(String, String)>,
    },
    /// The same calls as for shared folders, but with full paths in the guest.
    File {
        call: FileCall,
    },
    /// Types into whatever has the focus.
    Type {
        text: String,
    },
    Windows,
    /// Requests S4 through the guest service. A refusal is returned as an error.
    Hibernate,
    /// What the controls in a window are and say. 0 stands for the active window with its menus, and [`TASKBAR`]
    /// for the taskbar and the icons on the desktop.
    Elements {
        window: u64,
        limit: u32,
        /// Also controls that are scrolled out of sight.
        #[serde(default)]
        hidden: bool,
    },
    /// Does something with a control from an earlier answer.
    Act {
        element: u32,
        action: ElementAction,
    },
    /// What was last copied.
    Clipboard {
        /// The host understands an answer about files.
        #[serde(default)]
        files: bool,
    },
    /// Puts files of the guest into its clipboard, as if they had been copied there.
    CopyFiles {
        paths: Vec<String>,
    },
    /// Where the user's desktop keeps its files.
    Desktop,
    #[serde(other)]
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "do", rename_all = "snake_case")]
pub enum ElementAction {
    /// Whatever a click on it is for: pressing, choosing, checking, opening.
    Use,
    Focus,
    SetValue {
        value: String,
    },
    Expand,
    Collapse,
    /// Brings it into sight.
    Reveal,
    /// Only where it is now and how it looks.
    Look,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "answer", rename_all = "snake_case")]
pub enum Answer {
    Done,
    Started {
        pid: u32,
    },
    /// The payload is what [`FileReply`] says.
    File {
        result: Result<FileReply, FileError>,
    },
    /// The guest cannot type into this window, but a keyboard can. Scan codes in the order to press them.
    Keys {
        keys: Vec<KeyStroke>,
    },
    Windows {
        screen: Rect,
        active: u64,
        windows: Vec<GuestWindow>,
    },
    /// The payload is a JSON list of [`Element`], each after its parent.
    Elements {
        window: u64,
        title: String,
        /// There was more than the limit allowed.
        cut: bool,
    },
    Element {
        element: Element,
    },
    /// `None` when nothing that can be passed on was copied.
    Clipboard {
        kind: Option<ClipboardKind>,
    },
    Folder {
        path: String,
    },
    #[serde(other)]
    Unknown,
}

/// One key of the guest's keyboard, with what has to be held down for it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct KeyStroke {
    pub scancode: u8,
    #[serde(default)]
    pub extended: bool,
    #[serde(default)]
    pub shift: bool,
    #[serde(default)]
    pub ctrl: bool,
    #[serde(default)]
    pub alt: bool,
}

/// A control in a guest window.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct Element {
    /// Valid until the guest has described many more.
    pub id: u32,
    pub depth: u16,
    /// Such as `button`, `edit` or `check box`.
    pub role: String,
    pub name: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub value: String,
    /// What the program itself calls it.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub key: String,
    pub rect: Rect,
    /// Such as `focused`, `checked`, `disabled`, `expanded`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub states: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum HostMessage {
    Hello {
        protocol: u32,
        version: String,
    },
    Ping {
        token: u64,
    },
    /// Seconds and nanoseconds since the Unix epoch.
    SetTime {
        secs: i64,
        nanos: u32,
    },
    SetResolution {
        width: u32,
        height: u32,
    },
    /// The host's display scaling in percent, which the guest is to use as well. 0 leaves the guest alone.
    SetScale {
        percent: u32,
    },
    Clipboard {
        kind: ClipboardKind,
    },
    /// Starts or stops window tracking. While it is on, the guest hides its taskbar and lets windows
    /// maximize to `work_area`. `scale` is the host's display scaling in percent.
    Unity {
        enabled: bool,
        work_area: Rect,
        scale: u32,
    },
    WindowAction {
        id: u64,
        action: WindowAction,
    },
    MoveWindow {
        id: u64,
        rect: Rect,
    },
    GetIcon {
        id: u64,
    },
    /// The wheel was tilted, or two fingers moved sideways: positive to the right, 120 for a notch. The
    /// virtual mouse has no such wheel.
    ScrollSideways {
        delta: i32,
    },
    ListApps,
    Launch {
        path: String,
    },
    /// Begins a file copy onto the guest desktop; followed by `FileData` and `FileEnd`.
    FileStart {
        transfer: u64,
        name: String,
        size: u64,
    },
    FileData {
        transfer: u64,
    },
    FileEnd {
        transfer: u64,
    },
    FileCancel {
        transfer: u64,
    },
    Shutdown {
        reboot: bool,
    },
    /// Whether the guest may use shared folders, and whether they get a drive letter. The service inside the
    /// guest fills in where it offers them before it passes this on.
    SharedFolders {
        enabled: bool,
        map_drive: bool,
        #[serde(default)]
        port: u16,
    },
    /// Answers [`GuestMessage::Files`].
    FilesResult {
        request: u64,
        result: Result<FileReply, FileError>,
    },
    /// Answers [`GuestMessage::ClipboardFile`]. The payload is what was read.
    ClipboardFile {
        request: u64,
        result: Result<(), FileError>,
    },
    /// Answered with [`GuestMessage::Answer`]. `system` asks the service, which has all rights but no desktop,
    /// instead of the user.
    Ask {
        request: u64,
        system: bool,
        what: Ask,
    },
    /// The payload is for the standard input of a program started by request.
    RunInput {
        request: u64,
        /// Nothing more will follow.
        end: bool,
    },
    /// Ends a program and what it has started.
    RunStop {
        request: u64,
    },
    #[serde(other)]
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum GuestMessage {
    Hello {
        protocol: u32,
        version: String,
        os: String,
        hostname: String,
        /// The guest can track windows and an interactive user is signed in.
        unity: bool,
        /// The guest has a driver for our GPU, so the basic framebuffer is no longer needed.
        #[serde(default)]
        gpu_driver: bool,
        /// Whether the guest service currently supports putting Windows into S4.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        hibernation: Option<bool>,
    },
    Pong {
        token: u64,
    },
    Addresses {
        ips: Vec<String>,
    },
    Clipboard {
        kind: ClipboardKind,
    },
    /// Complete state, sent when anything changed. `work_area` excludes the guest taskbar.
    Windows {
        screen: Rect,
        work_area: Rect,
        active: u64,
        windows: Vec<GuestWindow>,
    },
    /// Payload is a PNG file.
    Icon {
        id: u64,
    },
    Apps {
        apps: Vec<GuestApp>,
    },
    FileAccepted {
        transfer: u64,
    },
    FileFailed {
        transfer: u64,
        reason: String,
    },
    FileDone {
        transfer: u64,
    },
    /// A call to the shared folders.
    Files {
        request: u64,
        call: FileCall,
    },
    /// Somebody pastes a file the host has offered with [`ClipboardKind::Files`]. The guest names it by its place in
    /// that offer and never by a path, so it can only get what the user has copied.
    ClipboardFile {
        request: u64,
        offer: u64,
        file: u32,
        offset: u64,
        length: u32,
    },
    Answer {
        request: u64,
        result: Result<Answer, String>,
    },
    /// The payload is UTF-8 text a program has written.
    RunOutput {
        request: u64,
        error: bool,
    },
    /// Comes after all output.
    RunEnded {
        request: u64,
        code: i32,
    },
    #[serde(other)]
    Unknown,
}

pub fn write_frame<M: Serialize>(out: &mut impl Write, message: &M, payload: &[u8]) -> io::Result<()> {
    let header = serde_json::to_vec(message)?;
    if header.len() > MAX_HEADER as usize || payload.len() > MAX_PAYLOAD as usize {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "message is too large"));
    }
    // One write per frame: ports deliver whole writes, so frames from different threads never interleave.
    let mut frame = Vec::with_capacity(12 + header.len() + payload.len());
    frame.extend_from_slice(&MARKER);
    frame.extend_from_slice(&(header.len() as u32).to_le_bytes());
    frame.extend_from_slice(&(payload.len() as u32).to_le_bytes());
    frame.extend_from_slice(&header);
    frame.extend_from_slice(payload);
    out.write_all(&frame)
}

/// Reads the next complete frame, skipping whatever is damaged. Fails only when `input` does.
pub fn read_frame<M: for<'de> Deserialize<'de>>(input: &mut impl Read) -> io::Result<(M, Vec<u8>)> {
    loop {
        skip_to_marker(input)?;
        let mut sizes = [0u8; 8];
        input.read_exact(&mut sizes)?;
        let header_len = u32::from_le_bytes(sizes[..4].try_into().unwrap());
        let payload_len = u32::from_le_bytes(sizes[4..].try_into().unwrap());
        if header_len > MAX_HEADER || payload_len > MAX_PAYLOAD {
            continue;
        }
        let header = read_exactly(input, header_len)?;
        let payload = read_exactly(input, payload_len)?;
        if let Ok(message) = serde_json::from_slice(&header) {
            return Ok((message, payload));
        }
    }
}

fn skip_to_marker(input: &mut impl Read) -> io::Result<()> {
    let mut matched = 0;
    let mut byte = [0u8];
    while matched < MARKER.len() {
        input.read_exact(&mut byte)?;
        // The first byte occurs only once in the marker, so a mismatch never has to look further back.
        matched = if byte[0] == MARKER[matched] { matched + 1 } else { (byte[0] == MARKER[0]) as usize };
    }
    Ok(())
}

/// Grows with the data received, so a claimed length alone cannot reserve memory.
fn read_exactly(input: &mut impl Read, len: u32) -> io::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    input.take(len as u64).read_to_end(&mut bytes)?;
    if bytes.len() != len as usize {
        return Err(io::ErrorKind::UnexpectedEof.into());
    }
    Ok(bytes)
}

/// Reduces a name from the other side to a plain file name, so a transfer cannot escape its folder.
pub fn safe_file_name(name: &str) -> Option<String> {
    let last = name.rsplit(['/', '\\']).next()?;
    let cleaned: String =
        last.chars().map(|c| if c.is_control() || r#"<>:"|?*"#.contains(c) { '_' } else { c }).collect();
    let cleaned = cleaned.trim().trim_end_matches('.').to_owned();
    (!cleaned.is_empty()).then_some(cleaned)
}

/// Whether Windows accepts `name` and takes it literally. It drops dots and spaces at the end, gives colons a
/// meaning of their own, and knows devices by names like `COM1.txt`.
pub fn is_plain_name(name: &str) -> bool {
    let stem = name.split('.').next().unwrap_or_default().trim_end().to_uppercase();
    let device = matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$")
        || ["COM", "LPT"].iter().any(|d| {
            stem.strip_prefix(d).is_some_and(|n| {
                n.chars().count() == 1 && n.chars().all(|c| c.is_ascii_digit() || matches!(c, '¹' | '²' | '³'))
            })
        });
    !name.is_empty()
        && name.encode_utf16().count() <= 255
        && !name.ends_with(['.', ' '])
        && !name.contains(|c: char| c.is_control() || r#"\/:*?"<>|"#.contains(c))
        && !device
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hibernation_capability_and_request_are_backward_compatible() {
        let mut hello = serde_json::json!({
            "type": "hello", "protocol": PROTOCOL, "version": "1", "os": "Windows",
            "hostname": "guest", "unity": false
        });
        let legacy: GuestMessage = serde_json::from_value(hello.clone()).unwrap();
        assert!(matches!(legacy, GuestMessage::Hello { hibernation: None, .. }));
        for supported in [true, false] {
            hello["hibernation"] = supported.into();
            let current: GuestMessage = serde_json::from_value(hello.clone()).unwrap();
            assert!(matches!(current, GuestMessage::Hello { hibernation: Some(value), .. } if value == supported));
        }
        let request = HostMessage::Ask { request: 42, system: true, what: Ask::Hibernate };
        let mut bytes = Vec::new();
        write_frame(&mut bytes, &request, &[]).unwrap();
        let (read, payload) = read_frame::<HostMessage>(&mut bytes.as_slice()).unwrap();
        assert_eq!(read, request);
        assert!(payload.is_empty());
    }

    #[test]
    fn frames_round_trip_back_to_back() {
        let mut wire = Vec::new();
        write_frame(&mut wire, &HostMessage::Clipboard { kind: ClipboardKind::Text }, "héllo".as_bytes()).unwrap();
        write_frame(&mut wire, &HostMessage::ListApps, &[]).unwrap();
        let mut input = wire.as_slice();
        let (message, payload) = read_frame::<HostMessage>(&mut input).unwrap();
        assert_eq!(message, HostMessage::Clipboard { kind: ClipboardKind::Text });
        assert_eq!(payload, "héllo".as_bytes());
        assert_eq!(read_frame::<HostMessage>(&mut input).unwrap().0, HostMessage::ListApps);
        assert!(input.is_empty());
    }

    #[test]
    fn damaged_frames_are_skipped() {
        let frame = |message: &GuestMessage, payload: &[u8]| {
            let mut wire = Vec::new();
            write_frame(&mut wire, message, payload).unwrap();
            wire
        };
        let good = frame(&GuestMessage::Pong { token: 2 }, b"abc");
        // The end of a frame that started before we connected, and a false start right before a real one.
        let mut wire = good[9..].to_vec();
        wire.extend_from_slice(&MARKER[..2]);
        wire.extend_from_slice(&good);
        // A length no honest peer would send, and a header that is not a message.
        wire.extend_from_slice(&MARKER);
        wire.extend_from_slice(&[4, 0, 0, 0, 255, 255, 255, 255]);
        wire.extend_from_slice(&MARKER);
        wire.extend_from_slice(&[2, 0, 0, 0, 0, 0, 0, 0, b'n', b'o']);
        wire.extend_from_slice(&good);
        let mut input = wire.as_slice();
        for _ in 0..2 {
            let (message, payload) = read_frame::<GuestMessage>(&mut input).unwrap();
            assert_eq!((message, payload.as_slice()), (GuestMessage::Pong { token: 2 }, b"abc".as_slice()));
        }
        assert_eq!(read_frame::<GuestMessage>(&mut input).unwrap_err().kind(), io::ErrorKind::UnexpectedEof);
        assert!(read_frame::<GuestMessage>(&mut &good[..good.len() - 1]).is_err());
    }

    #[test]
    fn messages_from_a_newer_version_are_tolerated() {
        let header = br#"{"type":"teleport","where":"mars"}"#;
        let mut wire = MARKER.to_vec();
        wire.extend_from_slice(&(header.len() as u32).to_le_bytes());
        wire.extend_from_slice(&0u32.to_le_bytes());
        wire.extend_from_slice(header);
        assert_eq!(read_frame::<GuestMessage>(&mut wire.as_slice()).unwrap().0, GuestMessage::Unknown);
        let ask = r#"{"type":"ask","request":7,"system":false,"what":{"ask":"dance","how":"fast"}}"#;
        let expected = HostMessage::Ask { request: 7, system: false, what: Ask::Unknown };
        assert_eq!(serde_json::from_str::<HostMessage>(ask).unwrap(), expected);
    }

    #[test]
    fn questions_about_the_clipboard_from_an_older_version_still_work() {
        let ask = |text: &str| serde_json::from_str::<Ask>(text).unwrap();
        assert_eq!(ask(r#"{"ask":"clipboard"}"#), Ask::Clipboard { files: false });
        assert_eq!(ask(r#"{"ask":"clipboard","files":true}"#), Ask::Clipboard { files: true });

        // What an older version made of the new question: the same one as before.
        #[derive(Debug, PartialEq, Deserialize)]
        #[serde(tag = "ask", rename_all = "snake_case")]
        enum Older {
            Clipboard,
            #[serde(other)]
            Unknown,
        }
        let older = |ask: &Ask| serde_json::from_str::<Older>(&serde_json::to_string(ask).unwrap()).unwrap();
        assert_eq!(older(&Ask::Clipboard { files: true }), Older::Clipboard);
        assert_eq!(older(&Ask::CopyFiles { paths: vec!["a".into()] }), Older::Unknown);
    }

    #[test]
    fn a_kind_of_clipboard_from_a_newer_version_is_skipped() {
        let mut wire = MARKER.to_vec();
        let header = br#"{"type":"clipboard","kind":"smell"}"#;
        wire.extend_from_slice(&(header.len() as u32).to_le_bytes());
        wire.extend_from_slice(&3u32.to_le_bytes());
        wire.extend_from_slice(header);
        wire.extend_from_slice(b"mud");
        write_frame(&mut wire, &HostMessage::ListApps, &[]).unwrap();
        assert_eq!(read_frame::<HostMessage>(&mut wire.as_slice()).unwrap().0, HostMessage::ListApps);
    }

    #[test]
    fn transferred_names_cannot_leave_their_folder() {
        assert_eq!(safe_file_name(r"..\..\Startup\evil.exe").as_deref(), Some("evil.exe"));
        assert_eq!(safe_file_name("/etc/passwd").as_deref(), Some("passwd"));
        assert_eq!(safe_file_name("a:b?.txt").as_deref(), Some("a_b_.txt"));
        assert_eq!(safe_file_name(".."), None);
        assert_eq!(safe_file_name("dir/"), None);
    }
}
