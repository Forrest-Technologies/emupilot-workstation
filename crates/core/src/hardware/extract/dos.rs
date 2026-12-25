//! Programs of DOS. A loader takes their headers away, so a file needs new ones.

use anyhow::{Result, ensure};

use super::super::running::dos::{PARAGRAPH, loaded};
use super::programs::{Format, Program, Rebuilt};
use super::source::{Source, get, put};

/// Before a program is what DOS says to it.
const PREFIX: u64 = 0x100;
const HEADER: usize = 32;
/// Memory of DOS ends a bit above this, if programs have all of it.
const ALL: u64 = 0x9_8000;
/// Where the list of places with segments begins in a file.
const RELOCATIONS: usize = 0x1C;
/// The largest program without headers.
const MOST_PLAIN: usize = 0xFF00;

/// Where the processor is in segments, which addresses alone do not say.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Segments {
    pub code: u16,
    pub stack: u16,
    pub pointer: u16,
}

/// A loaded program, or a file with the old kind of headers.
pub fn recognize(source: &Source, start: u64) -> Option<Program> {
    if let Some(length) = loaded(source, start) {
        let what = "program for DOS".into();
        return Some(Program::plain(Format::Dos, start, length, true, what, start + PREFIX));
    }
    let head = source.bytes(start, 0x40)?;
    let word = |at: usize| get(&head, at, 2).unwrap_or(0);
    let (last, pages, relocations, header) = (word(2), word(4), word(6), word(8) * PARAGRAPH);
    let length = (pages * 512).checked_sub(if last == 0 { 0 } else { 512u64.checked_sub(last)? })?;
    let is_one = head[..2] == *b"MZ"
        && header >= 0x1C
        && header < length
        && length <= 640 << 10
        && (relocations == 0 || (0x1C..header).contains(&word(24)) && word(24) + relocations * 4 <= header);
    let entry = start + header + ((word(22) * PARAGRAPH + word(20)) & 0xF_FFFF);
    is_one.then(|| Program::plain(Format::Dos, start, length, false, "program for DOS".into(), entry))
}

/// While DOS works for a program, it keeps the place of the program's stack in the prefix, and on that stack is where
/// the program goes on.
fn asked_dos(source: &Source, program: &Program) -> Option<Segments> {
    const STACK: u64 = 0x2E;
    /// Most versions put nine registers on it first.
    const MOST_REGISTERS: u64 = 16;
    let pointer = source.number(program.start + STACK, 2)?;
    let stack = source.number(program.start + STACK + 2, 2)?;
    let word = |at: u64| source.number(stack * PARAGRAPH + (at & 0xFFFF), 2);
    let is_inside = |at: u64| (program.start..program.start + program.length).contains(&at);
    (pointer..pointer + MOST_REGISTERS * 2).step_by(2).find_map(|at| {
        let (offset, code) = (word(at)?, word(at + 2)?);
        let next = code * PARAGRAPH + offset;
        let has_asked = is_inside(next) && source.number(next.checked_sub(2)?, 2) == Some(0x21CD);
        // After the address come the flags.
        has_asked.then_some(Segments { code: code as u16, stack: stack as u16, pointer: (at + 6) as u16 })
    })
}

pub fn rebuild(
    source: &Source,
    program: &Program,
    entry: Option<u64>,
    used: Option<u64>,
    segments: Option<Segments>,
) -> Result<Rebuilt> {
    let first = program.start + PREFIX;
    let (mut bytes, holes) = source.known(first, (program.length - PREFIX) as usize);
    let entry = entry.unwrap_or(program.entry);
    ensure!(
        (first..program.start + program.length).contains(&entry),
        "The entry {entry:#x} is not inside of the program."
    );
    let prefix = program.start / PARAGRAPH;
    let fits = |s: &Segments| (s.code as u64 * PARAGRAPH..(s.code as u64 + 0x1000) * PARAGRAPH).contains(&entry);
    let known = segments.filter(fits).or_else(|| asked_dos(source, program).filter(fits));
    // Those that begin right after the prefix and use one segment for everything are saved as they are. What is above
    // the stack is none of theirs.
    let is_plain = entry == first && known.is_some_and(|s| s.code as u64 == prefix);
    let top =
        known.map(|s| s.stack as u64 * PARAGRAPH + s.pointer as u64).filter(|top| *top > first).map(|t| t - first);
    if is_plain {
        bytes.truncate(top.unwrap_or(u64::MAX).min(MOST_PLAIN as u64) as usize);
    } else if let (Some(used), Some(top)) = (used, top) {
        // Behind that is what other programs have left. The stack is above the variables in nearly all of them.
        bytes.truncate(top.max(used.saturating_sub(PREFIX)) as usize);
    } else if let (Some(used), None) = (used.filter(|u| *u > PREFIX), known)
        && entry == first
        && used - PREFIX <= MOST_PLAIN as u64
    {
        // It was seen too late to know its segments, but it begins as those of one segment do, and is as small.
        bytes.truncate((used - PREFIX) as usize);
    }
    let length = bytes.iter().rposition(|b| *b != 0).map_or(0, |last| last + 1);
    ensure!(length > 0, "Nothing is left of the program.");
    bytes.truncate(length);
    if is_plain || entry == first && length <= MOST_PLAIN && known.is_none() {
        return Ok(Rebuilt { bytes, extension: "com", holes, notes: Vec::new() });
    }
    // All segments in a file count from where it is loaded.
    let base = prefix + PREFIX / PARAGRAPH;
    let code = known.map_or(entry / PARAGRAPH, |s| s.code as u64);
    let (stack, pointer) = known.map_or((code, 0xFFFE), |s| (s.stack as u64, s.pointer as u64));
    let all = program.length - PREFIX;
    let room = top.map_or(all, |t| t.min(all)).saturating_sub(length as u64).div_ceil(PARAGRAPH);
    // Most are given all there is. Those that want less need the rest later on.
    let most = match program.start + program.length < ALL {
        true => (all - length as u64) / PARAGRAPH,
        false => 0xFFFF,
    };
    // Segments in its code are those of this run. DOS changes them for each run, if the headers say where they are.
    let known_ones = [Some(base), known.map(|s| s.code as u64), known.map(|s| s.stack as u64)];
    let end = base + (length as u64).max(top.unwrap_or(0)).div_ceil(PARAGRAPH);
    let places = segment_places(&bytes, base..end, &known_ones);
    let header = (RELOCATIONS + places.len() * 4).next_multiple_of(HEADER);
    let whole = header + length;
    let mut file = vec![0; header];
    file[..2].copy_from_slice(b"MZ");
    for (index, at) in places.iter().enumerate() {
        let value = get(&bytes, *at, 2).unwrap_or(0);
        put(&mut bytes, *at, 2, value - base)?;
        // The place itself is written as a segment and what is left.
        put(&mut file, RELOCATIONS + index * 4, 4, ((*at as u64 / PARAGRAPH) << 16) | (*at as u64 % PARAGRAPH))?;
    }
    let fields = [
        (2, whole as u64 % 512),
        (4, (whole as u64).div_ceil(512)),
        (6, places.len() as u64),
        (8, header as u64 / PARAGRAPH),
        (10, room.min(0xFFFF)),
        (12, most),
        (14, stack.wrapping_sub(base) & 0xFFFF),
        (16, pointer),
        (20, entry - code * PARAGRAPH),
        (22, code.wrapping_sub(base) & 0xFFFF),
        (24, RELOCATIONS as u64),
    ];
    for (at, value) in fields {
        put(&mut file, at, 2, value)?;
    }
    file.extend(bytes);
    let mut notes = vec![format!(
        "Made new headers, because DOS keeps none. {} segments were found in its code that DOS sets when it loads the \
         program. In this run it was at segment {base:#x}.",
        places.len()
    )];
    if known.is_none() {
        notes.push("Its first stack is not known. The headers have a guess.".into());
    }
    Ok(Rebuilt { bytes: file, extension: "exe", holes, notes })
}

/// Where a loaded program has segments of its own, which are the values in `own`. Nothing says so, but a number that is
/// one of its segments and stands where instructions have a segment is one, and so is the same number wherever another
/// instruction has a number, or in a list of addresses. If one is taken for a segment by chance, that only matters
/// where the others would have been wrong.
fn segment_places(bytes: &[u8], own: std::ops::Range<u64>, known: &[Option<u64>]) -> Vec<usize> {
    /// The headers count them with 16 bits.
    const MOST: usize = 0x3FFF;
    let word = |at: usize| u16::from_le_bytes([bytes[at], bytes[at + 1]]) as u64;
    let byte = |at: Option<usize>| at.and_then(|i| bytes.get(i)).copied();
    // It is the second half of a distant call or jump.
    let is_target = |at: usize| matches!(byte(at.checked_sub(3)), Some(0x9A | 0xEA));
    // That leads to a function, which begins behind the end of another one, or at the start of its segment.
    let has_function = |at: usize| {
        let to = (word(at) - own.start) * PARAGRAPH + word(at - 2);
        let before = |by: usize| byte((to as usize).checked_sub(by));
        let is_code = byte(Some(to as usize)).is_some_and(|b| b != 0);
        is_code
            && (word(at - 2) == 0
                || matches!(before(1), Some(0xC3 | 0xCB | 0xCF | 0x90 | 0))
                || matches!(before(3), Some(0xC2 | 0xCA)))
    };
    // It goes to a segment register by way of another one, or of the stack.
    let is_loaded = |at: usize| match (byte(at.checked_sub(1)), byte(Some(at + 2)), byte(Some(at + 3))) {
        // The code of that register is in both instructions.
        (Some(register @ 0xB8..=0xBF), Some(0x8E), Some(more)) => more & 0xE7 == 0xC0 | register & 7,
        (Some(0x68), Some(0x07 | 0x1F), _) => true,
        _ => false,
    };
    // It is the number in an instruction that sets, compares or pushes one.
    let is_number = |at: usize| {
        let before = |by: usize| byte(at.checked_sub(by));
        // Which part of the second byte says where the number goes, by the length of what follows it.
        let has = |by: usize, fits: fn(u8) -> bool| {
            matches!(before(by), Some(0x81 | 0xC7)) && before(by - 1).is_some_and(fits)
        };
        matches!(before(1), Some(0xB8..=0xBF | 0x05 | 0x2D | 0x3D | 0x68))
            || has(2, |m| m >= 0xC0 || m < 0x40 && m & 7 != 6)
            || has(3, |m| m & 0xC0 == 0x40)
            || has(4, |m| m & 0xC0 == 0x80 || m & 0xC7 == 6)
    };
    let all: Vec<usize> = (0..bytes.len().saturating_sub(1)).filter(|at| own.contains(&word(*at))).collect();
    let mut counts = std::collections::HashMap::new();
    for at in &all {
        let sure = is_loaded(*at) || is_target(*at) && has_function(*at);
        *counts.entry(word(*at)).or_insert(0) += if sure { 2 } else { is_target(*at) as usize };
    }
    counts.retain(|value, count| *count > 1 || known.contains(&Some(*value)));
    let mut places = std::collections::BTreeSet::new();
    let all: std::collections::BTreeSet<usize> = all.into_iter().filter(|at| counts.contains_key(&word(*at))).collect();
    let sure = all.iter().filter(|at| is_loaded(**at) || is_target(**at));
    let numbers = all.iter().filter(|at| is_number(**at));
    // Addresses of two words are often in a list, and one after another has the segment.
    let list = all.iter().filter(|at| all.contains(&(**at + 4)) || at.checked_sub(4).is_some_and(|b| all.contains(&b)));
    for at in sure.chain(numbers).chain(list).copied() {
        // They cannot share a byte.
        if places.range(at.saturating_sub(1)..=at + 1).next().is_none() && places.len() < MOST {
            places.insert(at);
        }
    }
    places.into_iter().collect()
}

pub struct Joined {
    pub bytes: Vec<u8>,
    pub has_stub: bool,
}

/// A 32-bit program for DOS as a file: `image` begins at `first` in its segment, and the program at `entry`. The kind
/// of headers (COFF) is what the most common compiler makes, and nearly all tools read them. `stub` is the program that
/// loads it. Those that come with that compiler look for it behind themselves, and with others it gets a file alone.
pub fn with_large_part(stub: Option<&[u8]>, image: &[u8], first: u64, entry: u64) -> Result<Joined> {
    const NAME: &[u8] = b"go32stub";
    const BLOCK: usize = 512;
    const HEADERS: usize = 20 + 28 + 3 * 40;
    ensure!((first..first + image.len() as u64).contains(&entry), "The entry {entry:#x} is not inside of the program.");
    let used = image.iter().rposition(|b| *b != 0).map_or(1, |last| last + 1);
    // Loaders want three parts: code, variables, and those that begin as zero. Nothing says which is which, so the
    // first page after the entry begins the second.
    let cut = ((entry - first) as usize / 0x1000 + 1) * 0x1000;
    let cut = cut.min(used);
    let end = used.next_multiple_of(BLOCK).min(image.len()).max(cut);
    let mut file = vec![0; HEADERS.next_multiple_of(BLOCK)];
    let place = file.len() as u64;
    let (code, data, rest) = (cut as u64, (end - cut) as u64, (image.len() - end) as u64);
    let head = [(0, 2, 0x14C), (2, 2, 3), (16, 2, 28), (18, 2, 0x10F)];
    let more = [(20, 2, 0x10B), (24, 4, code), (28, 4, data), (32, 4, rest), (36, 4, entry), (40, 4, first)];
    for (at, width, value) in head.into_iter().chain(more).chain([(44, 4, first + code)]) {
        put(&mut file, at, width, value)?;
    }
    let parts = [
        (&b".text"[..], first, code, place, 0x20),
        (b".data", first + code, data, place + code, 0x40),
        (b".bss", first + code + data, rest, 0, 0x80),
    ];
    for (index, (name, at, size, raw, flags)) in parts.into_iter().enumerate() {
        let section = 48 + index * 40;
        file[section..section + name.len()].copy_from_slice(name);
        for (field, value) in [(8, at), (12, at), (16, size), (20, raw), (36, flags)] {
            put(&mut file, section + field, 4, value)?;
        }
    }
    file.extend(&image[..end]);
    let stub = stub.filter(|s| s[..2] == *b"MZ" && s.windows(NAME.len()).any(|w| w == NAME));
    let Some(stub) = stub else { return Ok(Joined { bytes: file, has_stub: false }) };
    let mut bytes = stub.to_vec();
    bytes.resize(stub.len().next_multiple_of(BLOCK), 0);
    let blocks = bytes.len() / BLOCK;
    put(&mut bytes, 2, 2, 0)?;
    put(&mut bytes, 4, 2, blocks as u64)?;
    // It wants that much less memory behind itself.
    let added = ((bytes.len() - stub.len()) as u64).div_ceil(PARAGRAPH);
    for at in [10, 12] {
        let wanted = get(&bytes, at, 2).filter(|w| *w != 0xFFFF);
        if let Some(wanted) = wanted {
            put(&mut bytes, at, 2, wanted.saturating_sub(added))?;
        }
    }
    bytes.extend(file);
    Ok(Joined { bytes, has_stub: true })
}

#[cfg(test)]
mod tests {
    use super::super::source::tests::of;
    use super::*;

    fn memory(content: &[u8]) -> Source<'static> {
        let mut block = vec![0; 0x2010];
        block[..5].copy_from_slice(&[b'Z', 0x01, 0x20, 0x00, 0x02]);
        block[16..18].copy_from_slice(&[0xCD, 0x20]);
        block[0x110..0x110 + content.len()].copy_from_slice(content);
        of(vec![(0x2_0000, block)])
    }

    #[test]
    fn a_small_program_is_saved_as_it_is() {
        let source = memory(b"\xB4\x4C\xCD\x21");
        let program = recognize(&source, 0x2_0010).unwrap();
        assert!(program.is_loaded && program.length == 0x2000);
        let made = rebuild(&source, &program, Some(0x2_0110), None, None).unwrap();
        assert_eq!((made.bytes.as_slice(), made.extension), (&b"\xB4\x4C\xCD\x21"[..], "com"));
    }

    #[test]
    fn a_small_program_that_was_seen_late_ends_where_it_has_written() {
        // Far above it is what others have left.
        let mut block = memory(&[0x90; 0x40]).known(0x2_0000, 0x2010).0;
        block[3..5].copy_from_slice(&[0x00, 0x20]);
        block.resize(0x2_0010, 0);
        block[0x1_FF00] = 0xFF;
        let source = of(vec![(0x2_0000, block)]);
        let program = recognize(&source, 0x2_0010).unwrap();
        assert_eq!(program.length, 0x2_0000);
        let made = |used| rebuild(&source, &program, Some(0x2_0110), used, None).unwrap();
        assert_eq!((made(Some(0x140)).bytes.len(), made(Some(0x140)).extension), (0x40, "com"));
        assert_eq!((made(None).bytes.len() > 0x1_0000, made(None).extension), (true, "exe"));
    }

    #[test]
    fn a_program_that_waits_for_dos_is_known_by_its_stack() {
        let mut content = vec![0; 0x1F00];
        content[..4].copy_from_slice(b"\xB4\x01\xCD\x21");
        // At 0x2001:0x1E00 are nine registers, and then where the program goes on.
        content[0x1D12..0x1D18].copy_from_slice(&[0x04, 0x01, 0x01, 0x20, 0x02, 0x02]);
        content[0x1D80] = 0xFF;
        let mut block = memory(&content).known(0x2_0000, 0x2010).0;
        block[0x10 + 0x2E..0x10 + 0x32].copy_from_slice(&[0x00, 0x1E, 0x01, 0x20]);
        let source = of(vec![(0x2_0000, block)]);
        let program = recognize(&source, 0x2_0010).unwrap();
        let expected = Segments { code: 0x2001, stack: 0x2001, pointer: 0x1E18 };
        assert_eq!(asked_dos(&source, &program), Some(expected));
        // The processor itself is in DOS.
        let elsewhere = Segments { code: 0x70, stack: 0xD8, pointer: 0x852 };
        let made = rebuild(&source, &program, None, None, Some(elsewhere)).unwrap();
        assert_eq!((made.extension, made.bytes.len()), ("com", 0x1D18), "nothing from above its stack");
    }

    #[test]
    fn a_program_above_the_first_megabyte_follows_the_one_that_starts_it() {
        let mut image = vec![0x90; 0x2800];
        image.resize(0x6000, 0);
        let read = |bytes: &[u8], at: usize| get(bytes, at, 4).unwrap();
        let alone = with_large_part(Some(b"MZ another one"), &image, 0x1000, 0x18B0).unwrap();
        assert!(!alone.has_stub);
        let bytes = &alone.bytes;
        assert_eq!((read(bytes, 0), read(bytes, 36)), (0x3_014C, 0x18B0));
        // Address, size and place in the file of each part.
        let parts = [48, 88, 128].map(|at| [12, 16, 20].map(|field| read(bytes, at + field)));
        assert_eq!(parts, [[0x1000, 0x1000, 0x200], [0x2000, 0x1800, 0x1200], [0x3800, 0x3800, 0]]);
        assert_eq!((bytes.len(), bytes[0x200], bytes[0x29FF]), (0x200 + 0x2800, 0x90, 0x90));

        let mut stub = vec![0; 0x230];
        stub[..2].copy_from_slice(b"MZ");
        stub[0x100..0x108].copy_from_slice(b"go32stub");
        let joined = with_large_part(Some(&stub), &image, 0x1000, 0x18B0).unwrap();
        // The loader looks where its own headers say that it ends.
        assert_eq!((joined.has_stub, get(&joined.bytes, 2, 4)), (true, Some(2 << 16)));
        assert!(joined.bytes[0x400..] == alone.bytes);
        assert!(with_large_part(None, &image, 0x1000, 0x800).is_err());
    }

    #[test]
    fn segments_in_code_are_found_again() {
        // mov ax, 2011 / mov ds, ax / push 2021 / pop es / call 2021:0004 / mov ax, 2100, which goes nowhere
        let code = [
            &[0xB8, 0x11, 0x20, 0x8E, 0xD8, 0x68, 0x21, 0x20, 0x07, 0x9A, 0x04, 0x00, 0x21, 0x20, 0xB8, 0x00, 0x21][..],
            &[0x90; 0x300],
        ]
        .concat();
        assert_eq!(segment_places(&code, 0x2011..0x2200, &[Some(0x2011)]), [1, 6, 12]);
        // cmp dx, 2011 / mov word [bp-2], 2011 / mov es, cx with what follows it / two addresses in a list / one alone
        let more = [
            &[0x81, 0xFA, 0x11, 0x20, 0xC7, 0x46, 0xFE, 0x11, 0x20, 0x8E, 0x11, 0x20][..],
            &[0, 0, 4, 0, 0x11, 0x20, 6, 0, 0x11, 0x20, 0, 0, 0, 0, 0, 0, 0, 0x11, 0x20, 0, 0],
        ]
        .concat();
        assert_eq!(segment_places(&more, 0x2011..0x2200, &[Some(0x2011)]), [2, 7, 16, 20]);
        let source = memory(&code);
        let program = recognize(&source, 0x2_0010).unwrap();
        let segments = Segments { code: 0x2011, stack: 0x2180, pointer: 0x80 };
        let made = rebuild(&source, &program, Some(0x2_0112), None, Some(segments)).unwrap();
        let word = |at: usize| get(&made.bytes, at, 2).unwrap();
        // Three of them, from the first paragraph on, and in the code only how far from its beginning.
        assert_eq!((word(6), word(8), word(0x1C), word(0x20), word(0x24)), (3, 4, 1, 6, 12));
        assert_eq!([1, 6, 12, 15].map(|at| word(0x40 + at)), [0, 0x10, 0x10, 0x2100]);
        assert!(recognize(&of(vec![(0x9000, made.bytes.clone())]), 0x9000).is_some(), "it is read as a file");
    }

    #[test]
    fn a_large_program_gets_headers_that_dos_understands() {
        let source = memory(&[0x90; 0x300]);
        let program = recognize(&source, 0x2_0010).unwrap();
        // The program begins at segment 0x2011, its code is 0x10 paragraphs further on.
        let segments = Segments { code: 0x2021, stack: 0x2100, pointer: 0x80 };
        let made = rebuild(&source, &program, Some(0x2_0215), Some(0x250), Some(segments)).unwrap();
        let word = |at: usize| get(&made.bytes, at, 2).unwrap();
        assert_eq!((word(20), word(22), word(14), word(16)), (5, 0x10, 0xEF, 0x80));
        assert_eq!((made.bytes.len(), word(10)), (32 + 0x300, 0xC7), "it needs memory up to its stack");
        let again = recognize(&of(vec![(0x9000, made.bytes.clone())]), 0x9000).unwrap();
        assert_eq!((again.length, again.entry), (made.bytes.len() as u64, 0x9000 + 32 + 0x105));
        assert!(!again.is_loaded);
        assert!(rebuild(&source, &program, Some(0x9_0000), None, None).is_err());
    }
}
