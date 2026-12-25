//! Embeds the manifest, icon and version information. The Windows SDK has no resource compiler for ARM64
//! hosts, so the resource file is written here; the format is a list of headers and blobs.

use std::path::{Path, PathBuf};

fn main() {
    println!("cargo::rerun-if-changed=res");
    println!("cargo::rerun-if-env-changed=EMUPILOT_RELEASE");
    let root = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").unwrap());
    let manifest = root.join("res/app.manifest");
    println!("cargo::rustc-link-arg=/MANIFEST:EMBED");
    println!("cargo::rustc-link-arg=/MANIFESTINPUT:{}", manifest.display());

    let out = PathBuf::from(std::env::var("OUT_DIR").unwrap()).join("app.res");
    let release = std::env::var("EMUPILOT_RELEASE").ok().filter(|v| !v.is_empty());
    let version = release.unwrap_or_else(|| std::env::var("CARGO_PKG_VERSION").unwrap());
    let mut res = entry(0, 0, 0, &[]);
    icon(&mut res, &root.join("res/app.ico"));
    res.extend(entry(16, 1, 0x0409, &version_info(&version)));
    std::fs::write(&out, res).unwrap();
    println!("cargo::rustc-link-arg-bins={}", out.display());
}

fn entry(kind: u16, name: u16, language: u16, data: &[u8]) -> Vec<u8> {
    let mut e = Vec::new();
    e.extend((data.len() as u32).to_le_bytes());
    e.extend(32u32.to_le_bytes());
    for value in [0xFFFF, kind, 0xFFFF, name] {
        e.extend(u16::to_le_bytes(value));
    }
    e.extend(0u32.to_le_bytes());
    // Moveable, pure, discardable: what resource compilers write.
    e.extend(if kind == 0 { 0u16 } else { 0x1030 }.to_le_bytes());
    e.extend(language.to_le_bytes());
    e.extend([0; 8]);
    e.extend(data);
    e.resize(e.len().next_multiple_of(4), 0);
    e
}

/// Splits an `.ico` file into one resource per size and a directory that lists them.
fn icon(res: &mut Vec<u8>, path: &Path) {
    let Ok(file) = std::fs::read(path) else { return };
    let count = u16::from_le_bytes([file[4], file[5]]);
    let mut directory = file[..6].to_vec();
    for index in 0..count {
        let at = 6 + index as usize * 16;
        let e = &file[at..at + 16];
        let size = u32::from_le_bytes(e[8..12].try_into().unwrap()) as usize;
        let offset = u32::from_le_bytes(e[12..16].try_into().unwrap()) as usize;
        directory.extend(&e[..12]);
        directory.extend((index + 1).to_le_bytes());
        res.extend(entry(3, index + 1, 0x0409, &file[offset..offset + size]));
    }
    res.extend(entry(14, 1, 0x0409, &directory));
}

fn version_info(version: &str) -> Vec<u8> {
    let numbers = version.split('-').next().unwrap();
    let parts: Vec<u16> = numbers.split('.').map(|p| p.parse().unwrap_or(0)).collect();
    let (high, low) = ((parts[0] as u32) << 16 | parts[1] as u32, (parts[2] as u32) << 16);
    let mut fixed = Vec::new();
    for value in [0xFEEF04BD, 0x10000, high, low, high, low, 0x3F, 0, 0x40004, 1, 0, 0, 0] {
        fixed.extend(u32::to_le_bytes(value));
    }
    let text = |key: &str, value: &str| block(key, 1, &wide(value), value.encode_utf16().count() + 1, &[]);
    let strings = [
        text("CompanyName", "Forrest Technologies"),
        text("FileDescription", "EmuPilot Workstation"),
        text("FileVersion", version),
        text("InternalName", "emupilot-workstation"),
        text("OriginalFilename", "emupilot-workstation.exe"),
        text("ProductName", "EmuPilot Workstation"),
        text("ProductVersion", version),
    ];
    let table = block("040904B0", 1, &[], 0, &strings);
    let translation = block("Translation", 0, &[0x09, 0x04, 0xB0, 0x04], 4, &[]);
    block(
        "VS_VERSION_INFO",
        0,
        &fixed,
        fixed.len(),
        &[block("StringFileInfo", 1, &[], 0, &[table]), block("VarFileInfo", 1, &[], 0, &[translation])],
    )
}

fn wide(text: &str) -> Vec<u8> {
    text.encode_utf16().chain([0]).flat_map(u16::to_le_bytes).collect()
}

/// Every level of version information has the same shape: length, value length, type, key, value, children.
fn block(key: &str, kind: u16, value: &[u8], value_len: usize, children: &[Vec<u8>]) -> Vec<u8> {
    let mut b = vec![0, 0];
    b.extend((value_len as u16).to_le_bytes());
    b.extend(kind.to_le_bytes());
    b.extend(wide(key));
    b.resize(b.len().next_multiple_of(4), 0);
    b.extend(value);
    for child in children {
        b.resize(b.len().next_multiple_of(4), 0);
        b.extend(child);
    }
    let len = (b.len() as u16).to_le_bytes();
    b[..2].copy_from_slice(&len);
    b
}
