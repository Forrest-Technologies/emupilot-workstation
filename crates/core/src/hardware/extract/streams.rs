//! Compressed data: which kind it is, and what is in it.

use std::io::Read;

use anyhow::{Result, bail};

use super::source::Source;

/// More than any kernel or image of a RAM disk unpacks to. Damaged data could go on forever.
const MOST: u64 = 512 << 20;
/// Memory for a decoder, in kilobytes.
const DICTIONARY: u32 = 256 << 10;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Packing {
    Gzip,
    Zlib,
    Zstd,
    Xz,
    Lzma,
    Lz4,
}

impl Packing {
    pub fn name(self) -> &'static str {
        match self {
            Packing::Gzip => "gzip",
            Packing::Zlib => "zlib",
            Packing::Zstd => "Zstandard",
            Packing::Xz => "XZ",
            Packing::Lzma => "LZMA",
            Packing::Lz4 => "LZ4",
        }
    }

    /// What data that starts like this seems to be. Only unpacking it proves that.
    pub fn of(head: &[u8]) -> Option<Self> {
        let size = |at: usize| super::source::get(head, at, 8);
        Some(match head {
            [0x1F, 0x8B, 8, flags, ..] if *flags < 0x20 => Packing::Gzip,
            [0x28, 0xB5, 0x2F, 0xFD, ..] => Packing::Zstd,
            [0xFD, b'7', b'z', b'X', b'Z', 0, ..] => Packing::Xz,
            [4, 0x22, 0x4D, 0x18, ..] | [2, 0x21, 0x4C, 0x18, ..] => Packing::Lz4,
            // The size of the dictionary, and the size of what is in it or that nobody knows.
            [0x5D, 0, 0, _, 0..=8, ..] if size(5).is_some_and(|s| s == u64::MAX || (1..MOST).contains(&s)) => {
                Packing::Lzma
            }
            [0x78, level @ (1 | 0x5E | 0x9C | 0xDA), ..] if (0x7800 + *level as u32).is_multiple_of(31) => {
                Packing::Zlib
            }
            _ => return None,
        })
    }
}

pub struct Unpacked {
    pub bytes: Vec<u8>,
    /// How many bytes it took up while it was packed.
    pub length: u64,
    /// It ends before its end, because the rest is damaged or missing.
    pub is_cut: bool,
}

pub fn unpack(source: &Source, address: u64, packing: Packing) -> Result<Unpacked> {
    let mut stream = source.reader(address);
    let mut bytes = Vec::new();
    let input = &mut stream;
    let result = match packing {
        Packing::Gzip => flate2::bufread::GzDecoder::new(input).take(MOST).read_to_end(&mut bytes),
        Packing::Zlib => flate2::bufread::ZlibDecoder::new(input).take(MOST).read_to_end(&mut bytes),
        Packing::Zstd => ruzstd::decoding::StreamingDecoder::new(input)
            .map_err(std::io::Error::other)
            .and_then(|d| d.take(MOST).read_to_end(&mut bytes)),
        Packing::Xz => lzma_rust2::XzReader::new_mem_limit(input, false, DICTIONARY).take(MOST).read_to_end(&mut bytes),
        Packing::Lzma => lzma_rust2::LzmaReader::new_mem_limit(input, DICTIONARY, None)
            .map_err(std::io::Error::other)
            .and_then(|d| d.take(MOST).read_to_end(&mut bytes)),
        Packing::Lz4 => lz4_flex::frame::FrameDecoder::new(input).take(MOST).read_to_end(&mut bytes),
    };
    let length = stream.taken();
    match result {
        Ok(_) if bytes.is_empty() => bail!("There is nothing in this {} data.", packing.name()),
        Ok(_) => Ok(Unpacked { is_cut: bytes.len() as u64 == MOST, bytes, length }),
        // The older kind of LZ4 has no end, so whatever follows it looks like damage.
        Err(_) if packing == Packing::Lz4 && source.number(address, 4) == Some(0x184C_2102) && !bytes.is_empty() => {
            Ok(Unpacked { bytes, length, is_cut: false })
        }
        Err(e) if bytes.is_empty() => bail!("This is not {} data, or it is damaged: {e}", packing.name()),
        Err(_) => Ok(Unpacked { bytes, length, is_cut: true }),
    }
}

#[cfg(test)]
mod tests {
    use std::io::Write;

    use super::super::source::tests::of;
    use super::*;

    fn text() -> Vec<u8> {
        (0..20_000u32).flat_map(|i| format!("line {i}\n").into_bytes()).collect()
    }

    /// Somewhere in memory, with other things behind it.
    fn in_memory(packed: &[u8]) -> Source<'static> {
        let mut bytes = packed.to_vec();
        bytes.extend([0xA5; 9000]);
        of(vec![(0x7_0123, bytes)])
    }

    #[test]
    fn packed_data_is_recognized_and_ends_where_it_ends() {
        let mut gzip = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
        gzip.write_all(&text()).unwrap();
        let mut zlib = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
        zlib.write_all(&text()).unwrap();
        let zstd = ruzstd::encoding::compress_to_vec(&text()[..], ruzstd::encoding::CompressionLevel::Fastest);
        let all =
            [(Packing::Gzip, gzip.finish().unwrap()), (Packing::Zlib, zlib.finish().unwrap()), (Packing::Zstd, zstd)];
        for (packing, packed) in all {
            assert_eq!(Packing::of(&packed), Some(packing));
            let found = unpack(&in_memory(&packed), 0x7_0123, packing).unwrap();
            assert!(found.bytes == text() && !found.is_cut, "{packing:?}");
            assert_eq!(found.length, packed.len() as u64, "{packing:?}");
        }
    }

    #[test]
    fn lzma_and_xz_and_lz4_are_understood() {
        // `Hello, world!`, as the tools for these formats write it.
        let lzma: &[u8] = &[
            93, 0, 0, 128, 0, 255, 255, 255, 255, 255, 255, 255, 255, 0, 36, 25, 73, 152, 111, 22, 2, 140, 232, 230,
            91, 177, 71, 198, 206, 183, 99, 255, 255, 60, 172, 0, 0,
        ];
        assert_eq!(Packing::of(lzma), Some(Packing::Lzma));
        assert_eq!(unpack(&in_memory(lzma), 0x7_0123, Packing::Lzma).unwrap().bytes, b"Hello, world!");
        // Blocks that were not worth compressing.
        let mut lz4 = vec![2, 0x21, 0x4C, 0x18, 14, 0, 0, 0, 0xD0];
        lz4.extend(b"Hello, world!");
        assert_eq!(Packing::of(&lz4), Some(Packing::Lz4));
        assert_eq!(unpack(&in_memory(&lz4), 0x7_0123, Packing::Lz4).unwrap().bytes, b"Hello, world!");
        assert_eq!(Packing::of(&[0xFD, b'7', b'z', b'X', b'Z', 0, 0, 4]), Some(Packing::Xz));
    }

    #[test]
    fn damaged_data_is_said_to_be_damaged() {
        let mut gzip = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
        gzip.write_all(&text()).unwrap();
        let mut packed = gzip.finish().unwrap();
        let half = packed.len() / 2;
        packed.truncate(half);
        packed.resize(half + 5000, 0xFF);
        let cut = unpack(&of(vec![(0, packed)]), 0, Packing::Gzip).unwrap();
        assert!(cut.is_cut && text().starts_with(&cut.bytes[..1000]));
        assert!(
            unpack(&of(vec![(0, vec![0x1F, 0x8B, 8, 0, 0, 0, 0, 0, 0, 0, 0xFF, 0xFF])]), 0, Packing::Gzip).is_err()
        );
        assert_eq!(Packing::of(b"MZ"), None);
        assert_eq!(Packing::of(&[0x78, 0x9D]), None);
    }
}
