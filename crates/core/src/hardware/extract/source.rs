//! Memory as something to take things out of: pages that are there, and pages that are not.

use std::cell::RefCell;
use std::collections::HashMap;
use std::io::{self, BufRead, Read};

use anyhow::{Result, ensure};

use super::super::paging::PAGE;

const SIZE: usize = PAGE as usize;
/// Pages that are kept, because headers and tables are looked at again and again.
const KEPT: usize = 4096;

/// Addresses that could not be read, from the first to the last.
pub type Hole = (u64, u64);

type Get<'a> = Box<dyn Fn(u64, &mut [u8]) -> bool + 'a>;

pub struct Source<'a> {
    /// Fills in one page, and says whether there is one.
    get: Get<'a>,
    /// Whether the processor may run what is at an address. Without it, all that is there may run.
    runs: Option<Box<dyn Fn(u64) -> bool + 'a>>,
    kept: RefCell<HashMap<u64, Option<Box<[u8; SIZE]>>>>,
}

impl<'a> Source<'a> {
    pub fn new(get: impl Fn(u64, &mut [u8]) -> bool + 'a) -> Self {
        Self { get: Box::new(get), runs: None, kept: RefCell::default() }
    }

    /// The same, where `runs` tells which addresses hold code that may run.
    pub fn with_code(mut self, runs: impl Fn(u64) -> bool + 'a) -> Self {
        self.runs = Some(Box::new(runs));
        self
    }

    /// Something is there, and the processor may run it.
    pub fn is_code(&self, address: u64) -> bool {
        self.is_there(address) && self.runs.as_ref().is_none_or(|runs| runs(address))
    }

    /// Calls `use_it` with the page, if it is there.
    fn page<T>(&self, address: u64, use_it: impl FnOnce(Option<&[u8; SIZE]>) -> T) -> T {
        let mut kept = self.kept.borrow_mut();
        if kept.len() >= KEPT {
            kept.clear();
        }
        let page = kept.entry(address & !(PAGE - 1)).or_insert_with_key(|at| {
            let mut bytes = Box::new([0; SIZE]);
            (self.get)(*at, &mut bytes[..]).then_some(bytes)
        });
        use_it(page.as_deref())
    }

    /// Fills in the page that begins at `address`, and says whether there is one.
    pub fn copy_page(&self, address: u64, bytes: &mut [u8]) -> bool {
        self.page(address, |page| page.map(|p| bytes.copy_from_slice(p)).is_some())
    }

    pub fn is_there(&self, address: u64) -> bool {
        self.page(address, |page| page.is_some())
    }

    /// All of it, or nothing.
    pub fn bytes(&self, address: u64, length: usize) -> Option<Vec<u8>> {
        address.checked_add(length as u64)?;
        let (bytes, holes) = self.known(address, length);
        holes.is_empty().then_some(bytes)
    }

    /// What there is, with zeros for what is not.
    pub fn known(&self, address: u64, length: usize) -> (Vec<u8>, Vec<Hole>) {
        let mut bytes = vec![0; length];
        let mut holes: Vec<Hole> = Vec::new();
        let mut done = 0;
        while done < length {
            let Some(at) = address.checked_add(done as u64) else { break };
            let start = (at % PAGE) as usize;
            let here = (SIZE - start).min(length - done);
            let part = &mut bytes[done..done + here];
            let is_there = self.page(at, |page| {
                if let Some(page) = page {
                    part.copy_from_slice(&page[start..start + here]);
                }
                page.is_some()
            });
            if !is_there {
                let last = at + (here as u64 - 1);
                match holes.last_mut() {
                    Some(hole) if hole.1.wrapping_add(1) == at => hole.1 = last,
                    _ => holes.push((at, last)),
                }
            }
            done += here;
        }
        (bytes, holes)
    }

    /// A number of up to 8 bytes, the lowest first.
    pub fn number(&self, address: u64, width: usize) -> Option<u64> {
        // Most fields fit on one cached page. Only assemble a buffer for a split field.
        address.checked_add(width as u64)?;
        if width == 0 {
            return Some(0);
        }
        let offset = (address % PAGE) as usize;
        if width <= SIZE - offset {
            return self.page(address, |page| get(page?, offset, width));
        }
        get(&self.bytes(address, width)?, 0, width)
    }

    /// Text up to its zero.
    pub fn text(&self, address: u64, most: usize) -> Option<String> {
        let (bytes, _) = self.known(address, most);
        let end = bytes.iter().position(|b| *b == 0)?;
        let text = std::str::from_utf8(&bytes[..end]).ok()?;
        (!text.is_empty() && text.bytes().all(|b| (0x20..0x7F).contains(&b))).then(|| text.to_owned())
    }

    /// How many bytes from `address` on satisfy `wanted`, up to `most`.
    pub fn run(&self, address: u64, most: u64, wanted: impl Fn(u8) -> bool) -> u64 {
        let mut done = 0;
        while done < most {
            let Some(at) = address.checked_add(done) else { break };
            let start = (at % PAGE) as usize;
            let room = ((SIZE - start) as u64).min(most - done) as usize;
            let count = self
                .page(at, |page| page.map_or(0, |p| p[start..start + room].iter().take_while(|b| wanted(**b)).count()));
            done += count as u64;
            if count < room {
                break;
            }
        }
        done
    }

    pub fn reader(&self, address: u64) -> Stream<'_, 'a> {
        Stream { source: self, start: address, at: address, piece: Vec::new(), used: 0 }
    }
}

/// Memory from an address on, up to the next hole.
pub struct Stream<'s, 'a> {
    source: &'s Source<'a>,
    start: u64,
    at: u64,
    piece: Vec<u8>,
    used: usize,
}

impl Stream<'_, '_> {
    /// How much was taken out.
    pub fn taken(&self) -> u64 {
        self.at - self.start - (self.piece.len() - self.used) as u64
    }
}

impl BufRead for Stream<'_, '_> {
    fn fill_buf(&mut self) -> io::Result<&[u8]> {
        if self.used == self.piece.len() {
            let room = (PAGE - self.at % PAGE) as usize;
            self.piece = self.source.bytes(self.at, room).unwrap_or_default();
            self.used = 0;
            self.at += self.piece.len() as u64;
        }
        Ok(&self.piece[self.used..])
    }

    fn consume(&mut self, amount: usize) {
        self.used += amount;
    }
}

impl Read for Stream<'_, '_> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        let piece = self.fill_buf()?;
        let count = piece.len().min(buffer.len());
        buffer[..count].copy_from_slice(&piece[..count]);
        self.consume(count);
        Ok(count)
    }
}

/// `n` as a number of the file it is written into, which may have no room for it.
pub fn put(bytes: &mut [u8], at: usize, width: usize, value: u64) -> Result<()> {
    let place = bytes.get_mut(at..at + width);
    ensure!(place.is_some() && (width == 8 || value >> (width * 8) == 0), "The headers are damaged.");
    place.unwrap().copy_from_slice(&value.to_le_bytes()[..width]);
    Ok(())
}

pub fn get(bytes: &[u8], at: usize, width: usize) -> Option<u64> {
    let bytes = bytes.get(at..at.checked_add(width)?)?;
    Some(bytes.iter().rev().fold(0, |sum, b| sum << 8 | *b as u64))
}

#[cfg(test)]
pub mod tests {
    use super::*;

    /// Memory that has these pieces and nothing else. Whole pages are there, as in a real machine.
    pub fn of(pieces: Vec<(u64, Vec<u8>)>) -> Source<'static> {
        Source::new(move |at, page| {
            let mut found = false;
            for (start, bytes) in &pieces {
                for (i, byte) in page.iter_mut().enumerate() {
                    let index = (at + i as u64).checked_sub(*start).map(|i| i as usize);
                    if let Some(b) = index.and_then(|i| bytes.get(i)) {
                        (*byte, found) = (*b, true);
                    }
                }
            }
            found
        })
    }

    #[test]
    fn numbers_match_the_byte_reader_even_at_page_edges() {
        let source = of(vec![(0x1000, (0..=255).cycle().take(0x2000).collect())]);
        for address in [0xfff, 0x1000, 0x1ffd, 0x1fff, 0x2fff, 0x3000, u64::MAX] {
            for width in 0..=8 {
                let expected = source.bytes(address, width).and_then(|b| get(&b, 0, width));
                assert_eq!(source.number(address, width), expected);
            }
        }
    }

    #[test]
    fn what_is_missing_is_zero_and_known() {
        let source = of(vec![(0x1000, vec![7; 0x1000]), (0x3000, vec![9; 0x800])]);
        assert!(source.is_there(0x1FFF) && !source.is_there(0x2000));
        assert_eq!(source.bytes(0x1FFE, 2), Some(vec![7, 7]));
        assert!(source.bytes(0x1FFE, 3).is_none() && source.bytes(u64::MAX, 2).is_none());
        let (bytes, holes) = source.known(0x1FFF, 0x1002);
        assert_eq!((bytes[0], bytes[1], bytes[0x1001]), (7, 0, 9));
        assert_eq!(holes, [(0x2000, 0x2FFF)]);
        assert_eq!(source.run(0x1800, 1 << 20, |b| b == 7), 0x800);
        assert_eq!(source.run(0x1800, 16, |b| b == 7), 16);
    }

    #[test]
    fn a_stream_knows_how_far_it_came() {
        let source = of(vec![(0x1000, (0..=255).cycle().take(0x1800).collect())]);
        let mut stream = source.reader(0x1FF0);
        let mut bytes = [0; 0x20];
        stream.read_exact(&mut bytes).unwrap();
        assert_eq!((bytes[0], bytes[0x10], stream.taken()), (0xF0, 0, 0x20));
        let mut rest = Vec::new();
        source.reader(0x2FFF).read_to_end(&mut rest).unwrap();
        assert_eq!(rest, [0], "the page is there as a whole, and nothing behind it");
    }
}
