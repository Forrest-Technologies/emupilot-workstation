//! DOS keeps a list of all blocks of memory below 640 KB, each with a header in front that says whose it is.

use anyhow::{Context, Result};

use super::super::atlas::Atlas;
use super::super::extract::Source;
use super::super::{Hardware, Space};
use super::{Running, letters};

pub const NAME: &str = "DOS";
/// Memory is counted in paragraphs.
pub const PARAGRAPH: u64 = 16;
/// Where the memory of the first PCs ended, in paragraphs, and with it the list.
const END: u64 = 0xA000;

pub fn programs(hardware: &Hardware, _: &Atlas) -> Result<Vec<Running>> {
    let eyes = super::eyes(hardware, Space::Physical, 0)?;
    let source = eyes.source();
    let blocks =
        (0x40..0x4000).find_map(|start| chain(&source, start)).context("There is no list of memory blocks.")?;
    let programs = blocks.iter().filter(|b| b.is_program(&source)).map(|block| {
        // Some versions keep no names. Then the environment behind the program says what it was started as.
        let name = letters(&source, block.at * PARAGRAPH + 8, 8).or_else(|| environment(&source, block.first()));
        let space = Space::Virtual { cpu: 0, table: None };
        let part = Some((block.first() * PARAGRAPH, block.size * PARAGRAPH));
        Running {
            part,
            image: part.map(|p| p.0),
            command: arguments(&source, block.first()),
            ..Running::new(name.unwrap_or_else(|| "A program".into()), space)
        }
    });
    Ok(programs.collect())
}

/// A block of memory, all in paragraphs.
struct Block {
    at: u64,
    owner: u64,
    size: u64,
}

impl Block {
    fn first(&self) -> u64 {
        self.at + 1
    }

    /// A program owns the block it is in, which begins with an instruction that ends it.
    fn is_program(&self, source: &Source) -> bool {
        self.owner == self.first() && source.bytes(self.first() * PARAGRAPH, 2).is_some_and(|b| b == [0xCD, 0x20])
    }
}

/// All blocks, if the list begins there.
fn chain(source: &Source, start: u64) -> Option<Vec<Block>> {
    let mut found = Vec::new();
    let mut at = start;
    loop {
        let head = source.bytes(at * PARAGRAPH, 5)?;
        let word = |i: usize| u16::from_le_bytes([head[i], head[i + 1]]) as u64;
        let block = Block { at, owner: word(1), size: word(3) };
        // The first one is the system's own.
        if !matches!(head[0], b'M' | b'Z') || (found.is_empty() && block.owner != 8) {
            return None;
        }
        at += block.size + 1;
        found.push(block);
        if at > END {
            return None;
        }
        if head[0] == b'Z' {
            return (found.len() >= 3 && at >= END / 4).then_some(found);
        }
    }
}

/// Whether a loaded program begins at an address, and how much memory it has.
pub fn loaded(source: &Source, address: u64) -> Option<u64> {
    let head = source.bytes(address.checked_sub(PARAGRAPH)?, 18)?;
    let word = |i: usize| u16::from_le_bytes([head[i], head[i + 1]]) as u64;
    let is_one = address.is_multiple_of(PARAGRAPH)
        && address < END * PARAGRAPH
        && matches!(head[0], b'M' | b'Z')
        && word(1) == address / PARAGRAPH
        && head[16..18] == [0xCD, 0x20];
    is_one.then(|| word(3) * PARAGRAPH).filter(|length| *length > 0x100)
}

/// What follows the name on the command line.
fn arguments(source: &Source, program: u64) -> String {
    let at = program * PARAGRAPH + 0x80;
    let length = source.number(at, 1).unwrap_or(0).min(126) as usize;
    let bytes = source.bytes(at + 1, length).unwrap_or_default();
    // The end of the line comes before that for programs that were started with more than they were given.
    let line = bytes.split(|b| matches!(b, 0 | b'\r')).next().unwrap_or_default();
    String::from_utf8_lossy(line).trim().to_owned()
}

/// The file a program was started from, which comes after its variables.
fn environment(source: &Source, program: u64) -> Option<String> {
    let segment = source.number(program * PARAGRAPH + 0x2C, 2).filter(|s| *s != 0)?;
    let bytes = source.known(segment * PARAGRAPH, 0x1000).0;
    let end = bytes.windows(2).position(|w| w == [0, 0])? + 4;
    let path = bytes.get(end..)?.split(|b| *b == 0).next()?;
    let name = super::file_name(std::str::from_utf8(path).ok()?).split('.').next()?.to_owned();
    (!name.is_empty() && name.is_ascii()).then_some(name)
}

#[cfg(test)]
mod tests {
    use super::super::super::extract::memory_of;
    use super::*;

    #[test]
    fn programs_of_dos_are_told_from_its_own_memory() {
        let mut memory = vec![0; 0xA_0000];
        let mut put = |at: usize, last: bool, owner: u16, size: u16, name: &[u8]| {
            memory[at * 16] = if last { b'Z' } else { b'M' };
            memory[at * 16 + 1..at * 16 + 3].copy_from_slice(&owner.to_le_bytes());
            memory[at * 16 + 3..at * 16 + 5].copy_from_slice(&size.to_le_bytes());
            memory[at * 16 + 8..at * 16 + 8 + name.len()].copy_from_slice(name);
        };
        put(0x200, false, 8, 0xFF, b"");
        put(0x300, false, 0x301, 0xFF, b"COMMAND");
        put(0x400, false, 0x301, 0xF, b"");
        put(0x410, true, 0x411, 0xA000 - 0x411, b"GAME");
        for program in [0x301, 0x411] {
            memory[program * 16..program * 16 + 2].copy_from_slice(&[0xCD, 0x20]);
        }
        memory[0x411 * 16 + 0x80..0x411 * 16 + 0x86].copy_from_slice(b"\x20 /x\r?");
        let source = memory_of(vec![(0, memory)]);
        assert!((0x40..0x200).all(|start| chain(&source, start).is_none()));
        let blocks = chain(&source, 0x200).unwrap();
        let programs: Vec<_> = blocks.iter().filter(|b| b.is_program(&source)).map(|b| b.first()).collect();
        assert_eq!(programs, [0x301, 0x411], "the block between them is only data of the first");
        assert_eq!(arguments(&source, 0x411), "/x");
        assert_eq!(loaded(&source, 0x4110), Some((0xA000 - 0x411) * 16));
        assert_eq!(loaded(&source, 0x4010), None);
    }
}
