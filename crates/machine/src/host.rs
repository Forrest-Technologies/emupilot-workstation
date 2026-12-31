//! Locate an installed or application-packaged QEMU distribution.
use crate::model::Arch;
use anyhow::{Context, Result, bail};
use std::path::{Path, PathBuf};
use std::process::Command;

#[cfg(windows)]
pub const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// Use the account's folder even when a relay inherited a reduced environment.
#[cfg(windows)]
pub fn local_app_data() -> Option<PathBuf> {
    use std::os::windows::ffi::OsStringExt;
    use windows::Win32::System::Com::CoTaskMemFree;
    use windows::Win32::UI::Shell::{FOLDERID_LocalAppData, KF_FLAG_DEFAULT, SHGetKnownFolderPath};

    // SAFETY: Windows returns a terminated path allocated by the COM allocator.
    // Copy it before freeing, including any unpaired UTF-16 code units.
    let known = unsafe {
        SHGetKnownFolderPath(&FOLDERID_LocalAppData, KF_FLAG_DEFAULT, None).ok().map(|text| {
            let path = std::ffi::OsString::from_wide(text.as_wide());
            CoTaskMemFree(Some(text.0.cast()));
            path
        })
    };
    known.or_else(|| std::env::var_os("LOCALAPPDATA")).filter(|p| !p.is_empty()).map(Into::into)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Accel {
    Whpx,
    #[cfg(any(target_os = "linux", target_os = "android"))]
    Kvm,
    #[cfg(target_os = "macos")]
    Hvf,
    Tcg,
}

impl Accel {
    pub fn label(self) -> &'static str {
        match self {
            Accel::Whpx => "Hardware virtualization (Windows Hypervisor Platform)",
            #[cfg(any(target_os = "linux", target_os = "android"))]
            Accel::Kvm => "Hardware virtualization (KVM)",
            #[cfg(target_os = "macos")]
            Accel::Hvf => "Hardware virtualization (Hypervisor.framework)",
            Accel::Tcg => "Software emulation",
        }
    }
}

fn executable(name: &str) -> String {
    if cfg!(target_os = "android") {
        format!("lib{name}.so")
    } else {
        format!("{name}{}", std::env::consts::EXE_SUFFIX)
    }
}

#[derive(Debug, Clone)]
pub struct Qemu {
    pub dir: PathBuf,
    pub version: (u32, u32, u32),
}

impl Qemu {
    /// Uses `configured` when set, otherwise the first standard location that has QEMU.
    pub fn locate(configured: Option<&Path>) -> Result<Self> {
        let mut candidates: Vec<PathBuf> = Vec::new();
        if let Some(dir) = configured {
            candidates.push(dir.to_owned());
        } else {
            if let Ok(exe) = std::env::current_exe()
                && let Some(dir) = exe.parent()
            {
                candidates.push(dir.join("qemu"));
            }
            #[cfg(windows)]
            for var in ["ProgramW6432", "ProgramFiles", "LOCALAPPDATA"] {
                if let Some(base) = std::env::var_os(var) {
                    candidates.push(Path::new(&base).join("qemu"));
                }
            }
            #[cfg(target_os = "macos")]
            candidates.extend(["/opt/homebrew/bin", "/usr/local/bin"].map(PathBuf::from));
            #[cfg(not(target_os = "android"))]
            if let Some(path) = std::env::var_os("PATH") {
                candidates.extend(std::env::split_paths(&path));
            }
        }
        let Some(dir) = candidates.into_iter().find(|d| d.join(executable("qemu-img")).is_file()) else {
            bail!(
                "QEMU was not found. Install the matching host build from qemu.org, or choose its folder in \
                 Edit > Preferences."
            );
        };
        let mut probe = Command::new(dir.join(executable("qemu-img")));
        #[cfg(target_os = "android")]
        packaged(&mut probe);
        #[cfg(windows)]
        std::os::windows::process::CommandExt::creation_flags(&mut probe, CREATE_NO_WINDOW);
        let output =
            probe.arg("--version").output().with_context(|| format!("running qemu-img in {}", dir.display()))?;
        if !output.status.success() {
            bail!("qemu-img --version failed ({}): {}", output.status, text_of(&output.stderr).trim());
        }
        let text = String::from_utf8_lossy(&output.stdout);
        let version = parse_version(&text).with_context(|| format!("unrecognised QEMU version: {}", text.trim()))?;
        Ok(Self { dir, version })
    }

    pub fn system_binary(&self, arch: Arch) -> PathBuf {
        self.dir.join(match arch {
            Arch::Aarch64 => executable("qemu-system-aarch64"),
            Arch::X86_64 => executable("qemu-system-x86_64"),
        })
    }

    pub fn img(&self) -> PathBuf {
        self.dir.join(executable("qemu-img"))
    }

    pub fn share(&self, file: &str) -> PathBuf {
        #[cfg(target_os = "android")]
        if let Some(root) = ANDROID_FILES.get() {
            return root.join("preview-1").join(file);
        }
        let adjacent = self.dir.join("share").join(file);
        if cfg!(windows) || adjacent.is_file() {
            return adjacent;
        }
        self.dir.join("../share/qemu").join(file)
    }

    pub fn version_text(&self) -> String {
        format!("{}.{}.{}", self.version.0, self.version.1, self.version.2)
    }
}

/// The way QEMU plays sound. On Windows it looks at the devices of this moment, because QEMU does not start when the
/// one that also records finds nothing to record from. Elsewhere it asks the QEMU `binary`, because builds differ in
/// what they can play through, and QEMU does not start with one it lacks.
pub fn audio(binary: &Path) -> &'static str {
    #[cfg(windows)]
    {
        let _ = binary;
        use windows::Win32::Media::Audio::{waveInGetNumDevs, waveOutGetNumDevs};
        let (speakers, microphones) = unsafe { (waveOutGetNumDevs(), waveInGetNumDevs()) };
        windows_audio(speakers > 0, microphones > 0)
    }
    #[cfg(target_os = "android")]
    {
        // The one in the package has no way to a speaker, and would not start with one that it does not know.
        let _ = binary;
        "none"
    }
    #[cfg(all(unix, not(target_os = "android")))]
    {
        use std::collections::HashMap;
        use std::sync::{Mutex, OnceLock};
        static KNOWN: OnceLock<Mutex<HashMap<PathBuf, &'static str>>> = OnceLock::new();
        let known = KNOWN.get_or_init(Default::default);
        if let Some(found) = known.lock().unwrap().get(binary) {
            return found;
        }
        let output = Command::new(binary).args(["-audiodev", "help"]).output();
        let listed = output.map(|o| String::from_utf8_lossy(&o.stdout).into_owned()).unwrap_or_default();
        let preferred: &[&'static str] =
            if cfg!(target_os = "macos") { &["coreaudio", "sdl"] } else { &["pa", "pipewire", "alsa", "sdl"] };
        let found = unix_audio(&listed, preferred);
        known.lock().unwrap().insert(binary.to_owned(), found);
        found
    }
}

/// The first of the preferred drivers that QEMU lists, or none: guests can still play sound, it just goes nowhere.
/// When QEMU could not be asked, the first one, as before.
#[cfg(any(test, all(unix, not(target_os = "android"))))]
fn unix_audio(listed: &str, preferred: &[&'static str]) -> &'static str {
    let names: Vec<&str> = listed.lines().map(str::trim).collect();
    // QEMU always lists none, so without it nothing was read.
    if !names.iter().any(|n| *n == "none" || n.eq_ignore_ascii_case("available audio drivers:")) {
        return preferred[0];
    }
    preferred.iter().copied().find(|p| names.contains(p)).unwrap_or("none")
}

#[cfg(windows)]
fn windows_audio(speakers: bool, microphones: bool) -> &'static str {
    match (speakers, microphones) {
        (true, true) => "dsound",
        (true, false) => "sdl",
        // Guests can still play sound, it just goes nowhere.
        (false, _) => "none",
    }
}

fn parse_version(text: &str) -> Option<(u32, u32, u32)> {
    let mut parts = text.split_once("version ")?.1.split(|c: char| !c.is_ascii_digit()).map(str::parse);
    Some((parts.next()?.ok()?, parts.next()?.ok()?, parts.next().and_then(Result::ok).unwrap_or(0)))
}

/// The code page in which Windows hands file names to QEMU. The app itself asks for UTF-8, so `CP_ACP` is another one.
#[cfg(windows)]
fn code_page() -> u32 {
    use windows::Win32::Globalization::CP_ACP;
    use windows::Win32::System::Registry::{HKEY_LOCAL_MACHINE, RRF_RT_REG_SZ, RegGetValueW};
    use windows::core::w;
    static FOUND: std::sync::OnceLock<u32> = std::sync::OnceLock::new();
    *FOUND.get_or_init(|| {
        let key = w!(r"SYSTEM\CurrentControlSet\Control\Nls\CodePage");
        let mut text = [0u16; 16];
        let mut size = size_of_val(&text) as u32;
        let to = Some(text.as_mut_ptr().cast());
        let result =
            unsafe { RegGetValueW(HKEY_LOCAL_MACHINE, key, w!("ACP"), RRF_RT_REG_SZ, None, to, Some(&mut size)) };
        let text = String::from_utf16_lossy(&text);
        result.ok().ok().and_then(|()| text.trim_end_matches('\0').parse().ok()).unwrap_or(CP_ACP)
    })
}

/// A name of a file the way QEMU has it, for example in an image. `None` if it is not text here.
#[cfg(windows)]
pub fn name_of(bytes: &[u8]) -> Option<String> {
    use windows::Win32::Globalization::{MB_ERR_INVALID_CHARS, MultiByteToWideChar};
    let convert =
        |to: Option<&mut [u16]>| unsafe { MultiByteToWideChar(code_page(), MB_ERR_INVALID_CHARS, bytes, to) as usize };
    if bytes.is_ascii() {
        return String::from_utf8(bytes.to_vec()).ok();
    }
    let mut wide = vec![0; convert(None)];
    let length = convert(Some(&mut wide));
    (length > 0).then(|| String::from_utf16(&wide[..length]).ok())?
}

#[cfg(not(windows))]
pub fn name_of(bytes: &[u8]) -> Option<String> {
    String::from_utf8(bytes.to_vec()).ok()
}

/// A message of QEMU, which can be in any encoding.
pub fn text_of(bytes: &[u8]) -> String {
    let text = std::str::from_utf8(bytes).ok().map(str::to_owned);
    text.or_else(|| name_of(bytes)).unwrap_or_else(|| String::from_utf8_lossy(bytes).into_owned())
}

/// The name of a file the way QEMU prints it as JSON. That can only hold UTF-8, so on Windows most letters outside of
/// ASCII are lost.
pub fn as_printed(name: &str) -> String {
    #[cfg(windows)]
    {
        use windows::Win32::Globalization::WideCharToMultiByte;
        let wide: Vec<u16> = name.encode_utf16().collect();
        let convert =
            |to: Option<&mut [u8]>| unsafe { WideCharToMultiByte(code_page(), 0, &wide, to, None, None) as usize };
        let mut bytes = vec![0; convert(None)];
        let length = convert(Some(&mut bytes));
        json_text(&bytes[..length])
    }
    #[cfg(not(windows))]
    json_text(name.as_bytes())
}

/// What QEMU makes of bytes that may not be UTF-8: one replacement character for each sequence that is not valid.
fn json_text(mut bytes: &[u8]) -> String {
    let mut text = String::new();
    while let Some(first) = bytes.first() {
        let announced = match first.leading_ones() as usize {
            n @ 2..=6 => n - 1,
            _ => 0,
        };
        let following = bytes[1..].iter().take(announced).take_while(|b| **b & 0xC0 == 0x80).count();
        let (sequence, rest) = bytes.split_at(1 + following);
        text.push_str(std::str::from_utf8(sequence).unwrap_or("\u{FFFD}"));
        bytes = rest;
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(windows)]
    #[test]
    fn starts_without_anything_to_record_from() {
        assert_eq!(windows_audio(true, true), "dsound");
        assert_eq!(windows_audio(true, false), "sdl");
        assert_eq!(windows_audio(false, true), "none");
        assert_eq!(windows_audio(false, false), "none");
    }

    #[test]
    fn plays_sound_only_through_what_this_qemu_has() {
        let linux: &[&str] = &["pa", "pipewire", "alsa", "sdl"];
        assert_eq!(unix_audio("Available audio drivers:\nnone\nalsa\npa\nsdl\n", linux), "pa");
        assert_eq!(unix_audio("Available audio drivers:\nnone\nalsa\noss\n", linux), "alsa");
        assert_eq!(unix_audio("Available audio drivers:\nnone\nwav\n", linux), "none");
        // A QEMU that could not be asked keeps the usual choice.
        assert_eq!(unix_audio("", linux), "pa");
    }

    #[test]
    fn prints_names_like_qemu() {
        let cases: [(&[u8], &str); 6] = [
            (b"plain.qcow2", "plain.qcow2"),
            ("Bücher 日本 😀".as_bytes(), "Bücher 日本 😀"),
            (b"B\xFCcher", "B\u{FFFD}cher"),
            // The second one looks like it belongs to the first.
            (b"\xFC\xB0.vmdk", "\u{FFFD}.vmdk"),
            (b"\xB0\xFF\xFE", "\u{FFFD}\u{FFFD}\u{FFFD}"),
            // Japanese Windows has letters that end in a backslash.
            (b"\x83\x5C", "\u{FFFD}\\"),
        ];
        for (bytes, expected) in cases {
            assert_eq!(json_text(bytes), expected);
        }
    }

    #[test]
    fn parses_version_banners() {
        assert_eq!(parse_version("qemu-img version 11.1.0 (v11.1.0)\nCopyright"), Some((11, 1, 0)));
        assert_eq!(parse_version("qemu-img version 10.2.50"), Some((10, 2, 50)));
        assert_eq!(parse_version("nonsense"), None);
    }

    #[test]
    fn resolves_local_programs() {
        let q = Qemu { dir: PathBuf::from("bin"), version: (11, 1, 0) };
        let expected = if cfg!(windows) {
            "qemu-img.exe"
        } else if cfg!(target_os = "android") {
            "libqemu-img.so"
        } else {
            "qemu-img"
        };
        assert_eq!(q.img(), Path::new("bin").join(expected));
        assert_ne!(q.system_binary(Arch::X86_64), q.system_binary(Arch::Aarch64));
    }
}

#[cfg(target_os = "android")]
pub static ANDROID_FILES: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();

#[cfg(target_os = "android")]
pub fn packaged(cmd: &mut Command) {
    if let Some(root) = ANDROID_FILES.get() {
        let lib = PathBuf::from(cmd.get_program()).parent().unwrap().to_owned();
        cmd.env("HOME", root)
            .env("TMPDIR", root)
            .env("XDG_CACHE_HOME", root)
            .env("XDG_CONFIG_HOME", root)
            .env("LD_LIBRARY_PATH", std::env::join_paths([lib, root.join("links")]).expect("private Android paths"));
    }
}
