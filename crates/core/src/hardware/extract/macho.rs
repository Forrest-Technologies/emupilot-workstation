//! Programs of Darwin and macOS (Mach-O).

use anyhow::{Context, Result, ensure};

use super::programs::{Format, Program, Rebuilt, machine};
use super::source::{Source, get, put};

const HEADER: usize = 32;
const MOST_COMMANDS: usize = 1 << 16;
const MOST: u64 = 1 << 30;
/// Commands in the headers.
const SEGMENT: u64 = 0x19;
const MAIN: u64 = 0x8000_0028;
const SIGNATURE: u64 = 0x1D;
/// What holds the program in place, and is not in memory.
const NOTHING: &str = "__PAGEZERO";
/// Addresses are changed by the loader there.
const LINKS: &str = "__LINKEDIT";

struct Segment {
    name: String,
    at: u64,
    size: u64,
    offset: u64,
    in_file: u64,
}

struct MachO {
    head: Vec<u8>,
    segments: Vec<Segment>,
    /// From the start of the program.
    entry: Option<u64>,
    signature: Option<usize>,
}

impl MachO {
    fn read(source: &Source, start: u64) -> Option<Self> {
        let head = source.bytes(start, HEADER)?;
        let size = get(&head, 20, 4)? as usize;
        if head[..4] != [0xCF, 0xFA, 0xED, 0xFE] || size > MOST_COMMANDS {
            return None;
        }
        let head = source.bytes(start, HEADER + size)?;
        let (mut segments, mut entry, mut signature) = (Vec::new(), None, None);
        let mut at = HEADER;
        for _ in 0..get(&head, 16, 4)? {
            let (kind, size) = (get(&head, at, 4)?, get(&head, at + 4, 4)? as usize);
            if size < 8 {
                return None;
            }
            match kind {
                SEGMENT => segments.push(Segment {
                    name: String::from_utf8_lossy(head.get(at + 8..at + 24)?).trim_end_matches('\0').to_owned(),
                    at: get(&head, at + 24, 8)?,
                    size: get(&head, at + 32, 8)?,
                    offset: get(&head, at + 40, 8)?,
                    in_file: get(&head, at + 48, 8)?,
                }),
                MAIN => entry = Some(get(&head, at + 8, 8)?),
                SIGNATURE => signature = Some(at),
                _ => {}
            }
            at += size;
        }
        segments.retain(|s| s.name != NOTHING && s.size > 0);
        (!segments.is_empty()).then_some(Self { head, segments, entry, signature })
    }

    fn first(&self) -> u64 {
        self.segments.iter().map(|s| s.at).min().unwrap_or(0)
    }
}

pub fn recognize(source: &Source, start: u64) -> Option<Program> {
    let found = MachO::read(source, start)?;
    let first = found.first();
    let end = found.segments.iter().map(|s| s.at.saturating_add(s.size)).max()?;
    let kind = match get(&found.head, 12, 4)? {
        1 => "object file",
        2 => "program",
        6 | 9 => "library",
        7 => "loader of programs",
        8 => "plug-in",
        11 => "kernel extension",
        _ => "file",
    };
    let processor = match get(&found.head, 4, 4)? {
        0x0100_0007 => machine(62),
        0x0100_000C => machine(183),
        _ => machine(0),
    };
    let mut program = Program::plain(
        Format::MachO,
        start,
        end - first,
        true,
        format!("{kind} for Darwin ({processor})"),
        start + found.entry.unwrap_or(0),
    );
    program.is_library = kind != "program";
    program.sections = found.segments.iter().map(|s| (s.name.clone(), start + (s.at - first), s.size)).collect();
    (program.length > 0 && program.length <= MOST).then_some(program)
}

pub fn rebuild(source: &Source, program: &Program, entry: Option<u64>) -> Result<Rebuilt> {
    let found = MachO::read(source, program.start).context("The headers are damaged.")?;
    let first = found.first();
    let mut made = Rebuilt { extension: "macho", ..Rebuilt::default() };
    let is_near = |s: &&Segment| s.at - first < program.length;
    for segment in found.segments.iter().filter(is_near) {
        ensure!(segment.offset.saturating_add(segment.in_file) <= MOST, "The headers are damaged.");
        let length = segment.in_file.min(segment.size) as usize;
        let (bytes, holes) = source.known(program.start + (segment.at - first), length);
        let rest = source
            .known(program.start + (segment.at - first) + length as u64, (segment.size as usize - length).min(1 << 26))
            .0;
        if rest.iter().any(|b| *b != 0) && segment.name != LINKS {
            made.notes.push(format!("{} has more in memory than fits into its file.", segment.name));
        }
        made.holes.extend(holes);
        let at = segment.offset as usize;
        made.bytes.resize(made.bytes.len().max(at + bytes.len()), 0);
        made.bytes[at..at + bytes.len()].copy_from_slice(&bytes);
    }
    ensure!(made.bytes.len() >= found.head.len(), "The headers are damaged.");
    if let Some(entry) = entry.filter(|e| *e != program.entry) {
        let offset = entry.checked_sub(program.start).filter(|o| *o < program.length);
        let offset = offset.with_context(|| format!("The entry {entry:#x} is not inside of the program."))?;
        let mut at = HEADER;
        let mut is_done = false;
        while let (Some(kind), Some(size)) = (get(&found.head, at, 4), get(&found.head, at + 4, 4)) {
            if kind == MAIN {
                put(&mut made.bytes, at + 8, 8, offset)?;
                is_done = true;
            }
            at += size.max(8) as usize;
        }
        made.notes.push(match is_done {
            true => format!("It begins at {entry:#x} now."),
            false => format!("The original one begins at {entry:#x}. Its headers have no place for that."),
        });
    }
    if found.signature.is_some() {
        made.notes.push("Its signature is the one of the old file. Sign it again before running it.".into());
    }
    if program.start != first {
        made.notes.push(format!(
            "It was loaded {:#x} higher than its headers say, and addresses in it are those.",
            program.start.wrapping_sub(first)
        ));
    }
    Ok(made)
}

#[cfg(test)]
mod tests {
    use super::super::source::tests::of;
    use super::*;

    #[test]
    fn a_program_of_darwin_becomes_a_file() {
        let mut image = vec![0u8; 0x3000];
        let mut put = |at: usize, width: usize, value: u64| put(&mut image, at, width, value).unwrap();
        for (at, value) in [(0, 0xFEED_FACF), (4, 0x0100_0007), (12, 2), (16, 4), (20, 72 * 3 + 24)] {
            put(at, 4, value);
        }
        // Nothing, code with the headers, and data of which the file has a part.
        for (i, numbers) in
            [[0, 1 << 32, 0, 0], [1 << 32, 0x1000, 0, 0x1000], [(1 << 32) + 0x1000, 0x2000, 0x1000, 0x800]]
                .iter()
                .enumerate()
        {
            put(32 + i * 72, 4, SEGMENT);
            put(36 + i * 72, 4, 72);
            for (n, number) in numbers.iter().enumerate() {
                put(56 + i * 72 + n * 8, 8, *number);
            }
        }
        put(32 + 216, 4, MAIN);
        put(36 + 216, 4, 24);
        put(40 + 216, 8, 0x500);
        for (i, name) in [NOTHING, "__TEXT", "__DATA"].iter().enumerate() {
            image[40 + i * 72..40 + i * 72 + name.len()].copy_from_slice(name.as_bytes());
        }
        image[0x1234] = 0x77;
        let start = 0x1_0234_5000;
        let source = of(vec![(start, image.clone())]);
        let program = recognize(&source, start).unwrap();
        assert_eq!((program.length, program.entry, program.is_library), (0x3000, start + 0x500, false));
        assert_eq!(program.what, "program for Darwin (x64)");
        let made = rebuild(&source, &program, Some(start + 0x700)).unwrap();
        assert_eq!((made.bytes.len(), made.bytes[0x1234]), (0x1800, 0x77));
        assert_eq!(get(&made.bytes, 40 + 216, 8), Some(0x700));
        assert!(rebuild(&source, &program, Some(start + 0x9000)).is_err());
    }
}
