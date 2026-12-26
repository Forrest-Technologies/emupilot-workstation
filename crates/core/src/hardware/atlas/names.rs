//! Symbols: what the builder of a kernel or program called its functions and variables.

use std::collections::HashMap;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

use anyhow::{Context, Result, bail, ensure};

/// How far behind a symbol of unknown size something still belongs to it.
const REACH: u64 = 1 << 20;
/// The most that is read of one table in a file.
const MOST: u64 = 1 << 30;

#[derive(Debug, Clone, PartialEq, Eq)]
struct Symbol {
    address: u64,
    size: u64,
    name: String,
}

/// The symbols of one file.
#[derive(Debug, Default)]
pub struct Symbols {
    /// Where they come from, for people.
    pub source: String,
    /// What has to be added because the system was loaded somewhere else than it was built for.
    pub slide: u64,
    /// In order of their addresses.
    all: Vec<Symbol>,
    by_name: HashMap<String, usize>,
}

impl Symbols {
    fn new(source: &str, mut all: Vec<Symbol>) -> Result<Self> {
        ensure!(!all.is_empty(), "There are no symbols in {source}. It may have been stripped.");
        ensure!(
            all.iter().any(|s| s.address != 0),
            "All addresses in {source} are zero. Linux only shows them to root, with kernel.kptr_restrict set to 0 or 1."
        );
        all.sort_by(|a, b| (a.address, &a.name).cmp(&(b.address, &b.name)));
        let mut by_name = HashMap::with_capacity(all.len());
        for (index, symbol) in all.iter().enumerate() {
            by_name.entry(symbol.name.clone()).or_insert(index);
        }
        Ok(Self { source: source.to_owned(), slide: 0, all, by_name })
    }

    /// Reads an ELF file, or lines as `nm`, `System.map` and `/proc/kallsyms` have them.
    pub fn load(file: &Path) -> Result<Self> {
        let source = file.file_name().unwrap_or_default().to_string_lossy().into_owned();
        let mut content = std::fs::File::open(file).with_context(|| format!("opening {}", file.display()))?;
        let mut magic = [0; 4];
        let is_elf = content.read_exact(&mut magic).is_ok() && &magic == b"\x7FELF";
        content.seek(SeekFrom::Start(0))?;
        let all = if is_elf {
            of_elf(&mut content)?
        } else {
            let mut text = Vec::new();
            content.take(MOST).read_to_end(&mut text)?;
            of_text(&String::from_utf8_lossy(&text))
        };
        Self::new(&source, all)
    }

    /// Lines as `nm` prints them.
    pub fn parse(source: &str, text: &str) -> Result<Self> {
        Self::new(source, of_text(text))
    }

    pub fn len(&self) -> usize {
        self.all.len()
    }

    pub fn address(&self, name: &str) -> Option<u64> {
        self.by_name.get(name).map(|i| self.all[*i].address.wrapping_add(self.slide))
    }

    /// The symbol an address belongs to, and how far it is from its beginning.
    pub fn at(&self, address: u64) -> Option<(&str, u64)> {
        let address = address.wrapping_sub(self.slide);
        let end = self.all.partition_point(|s| s.address <= address);
        let nearest = self.all[..end].last()?;
        // Several can begin at one address, and those that know their size know best.
        let same = self.all[..end].iter().rev().take_while(|s| s.address == nearest.address);
        let best = same.max_by_key(|s| (s.size > 0, std::cmp::Reverse(s.name.len())))?;
        let offset = address - best.address;
        let belongs = if best.size > 0 { offset < best.size } else { offset < REACH && best.address != 0 };
        belongs.then_some((best.name.as_str(), offset))
    }

    /// Where the symbol that `at` finds ends: after its size, or where the next one begins.
    pub fn end(&self, address: u64) -> Option<u64> {
        let (name, offset) = self.at(address)?;
        let start = address.wrapping_sub(self.slide) - offset;
        let known = self.all.iter().find(|s| s.address == start && s.name == name && s.size > 0);
        let end = match known {
            Some(symbol) => start + symbol.size,
            None => self.all[self.all.partition_point(|s| s.address <= start)..].first()?.address,
        };
        Some(end.wrapping_add(self.slide))
    }

    /// Names that contain `part`, in the order of their addresses.
    pub fn matching(&self, part: &str, most: usize) -> Vec<(&str, u64)> {
        let part = part.to_lowercase();
        let found = self.all.iter().filter(|s| s.name.to_lowercase().contains(&part));
        found.take(most).map(|s| (s.name.as_str(), s.address.wrapping_add(self.slide))).collect()
    }
}

/// `ffffffff81000000 T _text`, with a module behind it for some.
fn of_text(text: &str) -> Vec<Symbol> {
    let line = |line: &str| {
        let mut words = line.split_whitespace();
        let address = u64::from_str_radix(words.next()?.trim_start_matches("0x"), 16).ok()?;
        let (kind, name) = (words.next()?, words.next()?);
        // With `nm -S` a size comes before the letter.
        let (size, kind, name) = match kind.len() {
            1 => (0, kind, name),
            _ => (u64::from_str_radix(kind, 16).ok()?, name, words.next()?),
        };
        // Undefined ones have no address, and absolute ones are numbers rather than places.
        let is_place = kind.len() == 1 && !matches!(kind, "U" | "w" | "v" | "a" | "A" | "N");
        (is_place && !name.starts_with('$')).then(|| Symbol { address, size, name: name.to_owned() })
    };
    text.lines().filter_map(line).collect()
}

/// A part of an ELF file.
struct Section {
    name: u32,
    kind: u32,
    offset: u64,
    size: u64,
    link: u32,
}

struct Elf {
    is_wide: bool,
    sections: Vec<Section>,
    /// Which section has the names of the others.
    names: usize,
}

fn number(bytes: &[u8], at: usize, width: usize) -> Result<u64> {
    let part = bytes.get(at..at + width).context("The ELF file is damaged.")?;
    Ok(part.iter().rev().fold(0, |sum, b| sum << 8 | *b as u64))
}

fn read_at(file: &mut (impl Read + Seek), offset: u64, size: u64) -> Result<Vec<u8>> {
    ensure!(size <= MOST, "The ELF file is damaged or too large.");
    file.seek(SeekFrom::Start(offset))?;
    let mut bytes = Vec::new();
    file.take(size).read_to_end(&mut bytes)?;
    ensure!(bytes.len() as u64 == size, "The ELF file ends too early.");
    Ok(bytes)
}

impl Elf {
    fn open(file: &mut (impl Read + Seek)) -> Result<Self> {
        let head = read_at(file, 0, 52)?;
        ensure!(head.starts_with(b"\x7FELF"), "This is not an ELF file.");
        ensure!(head[5] == 1, "Only little-endian ELF files can be read.");
        let is_wide = head[4] == 2;
        let head = if is_wide { read_at(file, 0, 64)? } else { head };
        let (offset, size, count, names) = match is_wide {
            true => {
                (number(&head, 0x28, 8)?, number(&head, 0x3A, 2)?, number(&head, 0x3C, 2)?, number(&head, 0x3E, 2)?)
            }
            false => {
                (number(&head, 0x20, 4)?, number(&head, 0x2E, 2)?, number(&head, 0x30, 2)?, number(&head, 0x32, 2)?)
            }
        };
        ensure!(count > 0 && size >= if is_wide { 64 } else { 40 }, "This ELF file has no sections.");
        let table = read_at(file, offset, size * count)?;
        let section = |bytes: &[u8]| -> Result<Section> {
            let (offset, size, link) = match is_wide {
                true => (number(bytes, 0x18, 8)?, number(bytes, 0x20, 8)?, number(bytes, 0x28, 4)?),
                false => (number(bytes, 0x10, 4)?, number(bytes, 0x14, 4)?, number(bytes, 0x18, 4)?),
            };
            let (name, kind) = (number(bytes, 0, 4)? as u32, number(bytes, 4, 4)? as u32);
            Ok(Section { name, kind, offset, size, link: link as u32 })
        };
        let sections = table.chunks_exact(size as usize).map(section).collect::<Result<_>>()?;
        Ok(Self { is_wide, sections, names: names as usize })
    }
}

fn of_elf(file: &mut (impl Read + Seek)) -> Result<Vec<Symbol>> {
    let elf = Elf::open(file)?;
    // The whole table, or what is left of it for the loader.
    let table = [2, 11].iter().find_map(|kind| elf.sections.iter().find(|s| s.kind == *kind));
    let Some(table) = table else { return Ok(Vec::new()) };
    let strings = elf.sections.get(table.link as usize).context("The ELF file is damaged.")?;
    let (names, bytes) = (read_at(file, strings.offset, strings.size)?, read_at(file, table.offset, table.size)?);
    let mut all = Vec::new();
    for entry in bytes.chunks_exact(if elf.is_wide { 24 } else { 16 }) {
        let (info, section, address, size) = match elf.is_wide {
            true => (entry[4], number(entry, 6, 2)?, number(entry, 8, 8)?, number(entry, 16, 8)?),
            false => (entry[12], number(entry, 14, 2)?, number(entry, 4, 4)?, number(entry, 8, 4)?),
        };
        // Labels, variables and functions that are in this file.
        if !matches!(info & 15, 0..=2) || section == 0 || section == 0xFFF1 {
            continue;
        }
        let name = text_at(&names, number(entry, 0, 4)? as usize);
        if !name.is_empty() && !name.starts_with('$') {
            all.push(Symbol { address, size, name });
        }
    }
    Ok(all)
}

pub(super) fn text_at(names: &[u8], at: usize) -> String {
    let rest = names.get(at..).unwrap_or_default();
    let end = rest.iter().position(|b| *b == 0).unwrap_or(rest.len());
    String::from_utf8_lossy(&rest[..end]).into_owned()
}

/// The content of a section of an ELF file.
pub(super) fn section(file: &Path, wanted: &str) -> Result<Vec<u8>> {
    let mut content = std::fs::File::open(file).with_context(|| format!("opening {}", file.display()))?;
    let elf = Elf::open(&mut content)?;
    let strings = elf.sections.get(elf.names).context("The ELF file is damaged.")?;
    let names = read_at(&mut content, strings.offset, strings.size)?;
    let Some(found) = elf.sections.iter().find(|s| text_at(&names, s.name as usize) == wanted) else {
        bail!("{} has no section {wanted}.", file.display());
    };
    read_at(&mut content, found.offset, found.size)
}

/// Adds up `0x1000`, `pc` and `init_task + 0x10 - 8`. `known` says what names stand for.
pub fn evaluate(text: &str, mut known: impl FnMut(&str) -> Result<Option<u64>>) -> Result<u64> {
    let mut sum = 0u64;
    let mut rest = text.trim();
    ensure!(!rest.is_empty(), "An address is missing.");
    let mut minus = false;
    loop {
        let ends: Vec<usize> = rest.match_indices(['+', '-']).map(|m| m.0).chain([rest.len()]).collect();
        let number = super::super::parse_address(rest[..ends[0]].trim());
        let (value, end) = match number {
            Ok(value) if rest.starts_with(|c: char| c.is_ascii_digit()) => (value, ends[0]),
            number => {
                // Names have signs in them, as `libstdc++.so.6` and `ld-musl-x86_64.so.1` do, so the longest one
                // that is known counts. Of what is wrong with them, the shortest says the most.
                let mut wrong = None;
                let mut found = None;
                for &end in ends.iter().rev().filter(|end| !rest[..**end].trim().is_empty()) {
                    match known(rest[..end].trim()) {
                        Ok(Some(value)) => found = Some((value, end)),
                        Ok(None) => continue,
                        Err(e) => wrong = Some(e),
                    }
                    if found.is_some() {
                        break;
                    }
                }
                match (found, wrong) {
                    (Some(found), _) => found,
                    (None, Some(wrong)) => return Err(wrong),
                    (None, None) => (number?, ends[0]),
                }
            }
        };
        sum = if minus { sum.wrapping_sub(value) } else { sum.wrapping_add(value) };
        let Some(sign) = rest[end..].chars().next() else { return Ok(sum) };
        minus = sign == '-';
        rest = rest[end + 1..].trim_start();
    }
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;

    /// A small ELF file with two functions, a variable and a section of notes.
    pub fn elf(notes: &[u8]) -> Vec<u8> {
        let names = b"\0kernel_main\0tick\0ticks\0$x\0";
        let labels = b"\0.symtab\0.strtab\0.BTF\0";
        let mut symbols = vec![0; 24];
        for (name, info, address, size) in
            [(1u32, 2u8, 0x10_0000u64, 0x40u64), (13, 2, 0x10_0040, 0x10), (18, 1, 0x20_0000, 8), (24, 0, 0x10_0000, 0)]
        {
            symbols.extend(name.to_le_bytes());
            symbols.extend([info, 0, 1, 0]);
            symbols.extend(address.to_le_bytes());
            symbols.extend(size.to_le_bytes());
        }
        let mut file = b"\x7FELF\x02\x01\x01".to_vec();
        file.resize(64, 0);
        let mut headers = vec![0; 64];
        for (name, kind, link, content) in
            [(1u32, 2u32, 2u32, &symbols[..]), (9, 3, 0, names), (17, 1, 0, notes), (9, 3, 0, labels)]
        {
            let mut header = vec![0; 64];
            header[0..4].copy_from_slice(&name.to_le_bytes());
            header[4..8].copy_from_slice(&kind.to_le_bytes());
            header[0x18..0x20].copy_from_slice(&(file.len() as u64).to_le_bytes());
            header[0x20..0x28].copy_from_slice(&(content.len() as u64).to_le_bytes());
            header[0x28..0x2C].copy_from_slice(&link.to_le_bytes());
            headers.extend(header);
            file.extend(content);
        }
        let start = file.len() as u64;
        file[0x28..0x30].copy_from_slice(&start.to_le_bytes());
        for (at, value) in [(0x3A, 64u16), (0x3C, 5), (0x3E, 4)] {
            file[at..at + 2].copy_from_slice(&value.to_le_bytes());
        }
        file.extend(headers);
        file
    }

    #[test]
    fn symbols_of_a_kernel_file() {
        let path = std::env::temp_dir().join(format!("fte-names-{}.elf", std::process::id()));
        std::fs::write(&path, elf(b"note")).unwrap();
        let mut symbols = Symbols::load(&path).unwrap();
        assert_eq!(section(&path, ".BTF").unwrap(), b"note");
        assert!(section(&path, ".debug_info").is_err());
        std::fs::remove_file(&path).unwrap();
        assert_eq!(symbols.len(), 3);
        assert_eq!(symbols.address("tick"), Some(0x10_0040));
        assert_eq!(symbols.at(0x10_0048), Some(("tick", 8)));
        assert_eq!(symbols.at(0x10_0050), None, "beyond its end");
        symbols.slide = 0xFFFF_0000_0000_0000;
        assert_eq!(symbols.address("kernel_main"), Some(0xFFFF_0000_0010_0000));
        assert_eq!(symbols.at(0xFFFF_0000_0020_0000), Some(("ticks", 0)));
        assert_eq!(symbols.matching("TICK", 9).len(), 2);
        let cut = elf(b"")[..500].to_vec();
        assert!(of_elf(&mut std::io::Cursor::new(cut)).is_err());
    }

    #[test]
    fn symbols_as_text() {
        let text = "ffffffff81000000 T _text\nffffffff81000000 T _stext\nffffffff81a00b40 t asm_exc_page_fault\n\
                    0000000000000000 A fixed_percpu_data\n                 U printf\n\
                    ffffffffc0000000 t helper\t[module]\nffffffff82000000 0000000000000008 D ticks\nnonsense";
        let symbols = Symbols::new("System.map", of_text(text)).unwrap();
        assert_eq!(symbols.len(), 5);
        assert_eq!(symbols.at(0xFFFF_FFFF_8100_0010), Some(("_text", 0x10)), "the shorter of two names");
        assert_eq!(symbols.at(0xFFFF_FFFF_8200_0007), Some(("ticks", 7)));
        assert_eq!(symbols.at(0xFFFF_FFFF_8200_0008), None);
        assert_eq!(symbols.at(0xFFFF_FFFF_9000_0000), None, "too far away from anything");
        assert!(Symbols::new("x", of_text("0000000000000000 T a")).unwrap_err().to_string().contains("kptr_restrict"));
        assert!(Symbols::new("x", Vec::new()).is_err());
    }

    #[test]
    fn addresses_can_be_added_up() {
        let mut asked = 0;
        let mut value = |text: &str| {
            evaluate(text, |name| {
                asked += 1;
                Ok(match name {
                    "x0" => Some(0x100),
                    "init_task" => Some(0xFFFF_FFFF_8200_0000),
                    _ => None,
                })
            })
        };
        assert_eq!(value("0x1000").unwrap(), 0x1000);
        assert_eq!(value(" 4096 ").unwrap(), 4096);
        assert_eq!(value("x0 + 0x10 - 8").unwrap(), 0x108);
        assert_eq!(value("init_task+8").unwrap(), 0xFFFF_FFFF_8200_0008);
        assert_eq!(value("ffff800012340000").unwrap(), 0xFFFF_8000_1234_0000);
        assert!(value("").is_err() && value("r99").is_err() && value("x0+").is_err());
        let named = |text: &str| {
            evaluate(text, |name| match name {
                "libstdc++.so.6" => Ok(Some(0x7000)),
                "ld-musl-x86_64.so.1!malloc" => Ok(Some(0x8000)),
                "7z.dll" => Ok(Some(0x9000)),
                "ld" => Ok(Some(1)),
                name if name.starts_with("libc!") => bail!("libc offers nothing called '{}'.", &name[5..]),
                _ => Ok(None),
            })
        };
        assert_eq!(named("libstdc++.so.6 + 0x10").unwrap(), 0x7010);
        assert_eq!(named("ld-musl-x86_64.so.1!malloc+4-1").unwrap(), 0x8003, "the longest name, and not `ld`");
        assert_eq!(named("0x10 + 7z.dll").unwrap(), 0x9010, "a name can begin like a number");
        assert_eq!(named("libc!mallok+8").unwrap_err().to_string(), "libc offers nothing called 'mallok'.");
        asked = 0;
        assert!(evaluate("0x10+1", |_| bail!("not needed")).is_ok());
        assert_eq!(asked, 0);
    }
}
