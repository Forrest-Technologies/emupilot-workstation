//! Locate an installed or application-packaged QEMU distribution.
use crate::model::Arch;
use anyhow::{Context, Result, bail};
use std::path::{Path, PathBuf};
use std::process::Command;

#[cfg(windows)]
pub const CREATE_NO_WINDOW: u32 = 0x0800_0000;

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

fn parse_version(text: &str) -> Option<(u32, u32, u32)> {
    let mut parts = text.split_once("version ")?.1.split(|c: char| !c.is_ascii_digit()).map(str::parse);
    Some((parts.next()?.ok()?, parts.next()?.ok()?, parts.next().and_then(Result::ok).unwrap_or(0)))
}

/// Text that QEMU printed or wrote to an image. On Windows that is in the code page of the system, for example when
/// the name of a file has an umlaut.
pub fn text_of(bytes: &[u8]) -> String {
    if let Ok(text) = std::str::from_utf8(bytes) {
        return text.to_owned();
    }
    #[cfg(windows)]
    {
        use windows::Win32::Globalization::{CP_ACP, MULTI_BYTE_TO_WIDE_CHAR_FLAGS, MultiByteToWideChar};
        let convert = |to: Option<&mut [u16]>| unsafe {
            MultiByteToWideChar(CP_ACP, MULTI_BYTE_TO_WIDE_CHAR_FLAGS(0), bytes, to) as usize
        };
        let mut wide = vec![0; convert(None)];
        let length = convert(Some(&mut wide));
        if length > 0 {
            return String::from_utf16_lossy(&wide[..length]);
        }
    }
    String::from_utf8_lossy(bytes).into_owned()
}

/// The name of a file the way QEMU prints it as JSON. That can only hold UTF-8, so on Windows most letters outside of
/// ASCII are lost.
pub fn as_printed(name: &str) -> String {
    #[cfg(windows)]
    {
        use windows::Win32::Globalization::{CP_ACP, WideCharToMultiByte};
        let wide: Vec<u16> = name.encode_utf16().collect();
        let convert = |to: Option<&mut [u8]>| unsafe { WideCharToMultiByte(CP_ACP, 0, &wide, to, None, None) as usize };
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
