//! What a file says about how it wants to be started.

use std::{fs::File, os::unix::fs::FileExt};

use crate::sys::Errno;

/// `EM_AARCH64`
pub const ARM64: u16 = 183;

/// A part of a program that has to be in memory.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Load {
    pub offset: u64,
    pub address: u64,
    pub in_file: u64,
    pub in_memory: u64,
    pub align: u64,
    pub read: bool,
    pub write: bool,
    pub execute: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Elf {
    pub machine: u16,
    /// It can be anywhere in memory.
    pub moves: bool,
    pub entry: u64,
    /// Where its headers are once it is loaded.
    pub headers: u64,
    pub count: u16,
    pub loads: Vec<Load>,
    /// The program that has to load its libraries.
    pub interpreter: Option<Vec<u8>>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Start {
    Program(Elf),
    Script { interpreter: Vec<u8>, argument: Option<Vec<u8>> },
}

fn u16_at(data: &[u8], at: usize) -> u16 {
    u16::from_le_bytes(data[at..at + 2].try_into().unwrap())
}

fn u32_at(data: &[u8], at: usize) -> u32 {
    u32::from_le_bytes(data[at..at + 4].try_into().unwrap())
}

fn u64_at(data: &[u8], at: usize) -> u64 {
    u64::from_le_bytes(data[at..at + 8].try_into().unwrap())
}

fn script(head: &[u8]) -> Result<Start, Errno> {
    let end = head.iter().position(|b| *b == b'\n').unwrap_or(head.len());
    let line = head[2..end].trim_ascii();
    let split = line.iter().position(|b| matches!(b, b' ' | b'\t')).unwrap_or(line.len());
    let (interpreter, argument) = (line[..split].to_vec(), line[split..].trim_ascii().to_vec());
    if interpreter.is_empty() {
        return Err(libc::ENOEXEC);
    }
    // Everything after the interpreter is one argument, as it is on Linux.
    Ok(Start::Script { interpreter, argument: (!argument.is_empty()).then_some(argument) })
}

pub fn read(file: &File) -> Result<Start, Errno> {
    let mut head = [0; 256];
    let mut have = 0;
    while have < head.len() {
        match file.read_at(&mut head[have..], have as u64) {
            Ok(0) => break,
            Ok(n) => have += n,
            Err(e) => return Err(e.raw_os_error().unwrap_or(libc::EIO)),
        }
    }
    let head = &head[..have];
    if head.starts_with(b"#!") {
        return script(head);
    }
    // 64 bits, little endian, and as a program or a library.
    if have < 64 || !head.starts_with(b"\x7fELF\x02\x01") || !matches!(u16_at(head, 16), 2 | 3) {
        return Err(libc::ENOEXEC);
    }
    let (at, size, count) = (u64_at(head, 32), u16_at(head, 54), u16_at(head, 56));
    if size != 56 || count == 0 || count > 256 {
        return Err(libc::ENOEXEC);
    }
    let mut table = vec![0; size as usize * count as usize];
    file.read_exact_at(&mut table, at).map_err(|_| libc::ENOEXEC)?;
    let mut elf = Elf {
        machine: u16_at(head, 18),
        moves: u16_at(head, 16) == 3,
        entry: u64_at(head, 24),
        headers: 0,
        count,
        loads: Vec::new(),
        interpreter: None,
    };
    for entry in table.as_chunks::<56>().0 {
        let flags = u32_at(entry, 4);
        let load = Load {
            offset: u64_at(entry, 8),
            address: u64_at(entry, 16),
            in_file: u64_at(entry, 32),
            in_memory: u64_at(entry, 40),
            align: u64_at(entry, 48).max(1),
            read: flags & 4 != 0,
            write: flags & 2 != 0,
            execute: flags & 1 != 0,
        };
        match u32_at(entry, 0) {
            1 => {
                let sane = load.in_file <= load.in_memory
                    && load.align.is_power_of_two()
                    && load.address.checked_add(load.in_memory).is_some_and(|end| end < 1 << 47)
                    && load.offset.checked_add(load.in_file).is_some();
                if !sane {
                    return Err(libc::ENOEXEC);
                }
                if (load.offset..load.offset + load.in_file).contains(&at) {
                    elf.headers = load.address + (at - load.offset);
                }
                elf.loads.push(load);
            }
            3 => {
                if !(2..=4096).contains(&load.in_file) {
                    return Err(libc::ENOEXEC);
                }
                let mut name = vec![0; load.in_file as usize];
                file.read_exact_at(&mut name, load.offset).map_err(|_| libc::ENOEXEC)?;
                name.truncate(name.iter().position(|b| *b == 0).ok_or(libc::ENOEXEC)?);
                elf.interpreter = Some(name);
            }
            _ => {}
        }
    }
    if elf.loads.is_empty() || !elf.loads.is_sorted_by_key(|l| l.address) {
        return Err(libc::ENOEXEC);
    }
    Ok(Start::Program(elf))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn read_bytes(content: &[u8]) -> Result<Start, Errno> {
        let path = std::env::temp_dir().join(format!("emupilot-elf-{}", uuid::Uuid::new_v4()));
        fs::write(&path, content).unwrap();
        let start = read(&File::open(&path).unwrap());
        fs::remove_file(path).unwrap();
        start
    }

    #[test]
    fn scripts_name_their_interpreter() {
        let script = |interpreter: &str, argument: Option<&str>| {
            let argument = argument.map(|a| a.as_bytes().to_vec());
            Ok(Start::Script { interpreter: interpreter.into(), argument })
        };
        assert_eq!(read_bytes(b"#!/bin/sh\necho"), script("/bin/sh", None));
        assert_eq!(read_bytes(b"#! /usr/bin/env  -S a b \nx"), script("/usr/bin/env", Some("-S a b")));
        assert_eq!(read_bytes(b"#!\n"), Err(libc::ENOEXEC));
        assert_eq!(read_bytes(b"echo hello"), Err(libc::ENOEXEC), "a shell runs these itself");
        assert_eq!(read_bytes(b""), Err(libc::ENOEXEC));
    }

    #[test]
    fn broken_programs_are_refused() {
        let mut elf = vec![0; 64 + 56];
        elf[..6].copy_from_slice(b"\x7fELF\x02\x01");
        elf[16] = 3;
        elf[18] = ARM64 as u8;
        elf[32] = 64;
        elf[54] = 56;
        elf[56] = 1;
        assert_eq!(read_bytes(&elf), Err(libc::ENOEXEC), "nothing to load");
        elf[64] = 1;
        elf[64 + 32] = 120;
        assert_eq!(read_bytes(&elf), Err(libc::ENOEXEC), "more in the file than in memory");
        elf[64 + 40] = 120;
        let Ok(Start::Program(program)) = read_bytes(&elf) else { panic!("this one is fine") };
        assert_eq!((program.machine, program.moves, program.headers, program.loads.len()), (ARM64, true, 64, 1));
        elf[64 + 23] = 0xff;
        assert_eq!(read_bytes(&elf), Err(libc::ENOEXEC), "beyond the end of memory");
    }
}
