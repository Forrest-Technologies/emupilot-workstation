//! Read-only access to ISO 9660 images, enough to identify install media and copy drivers out of them.

use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

use anyhow::{Context, Result, bail};

const SECTOR: u64 = 2048;
/// Directories and files larger than this are not something we ever read into memory.
const MAX_EXTENT: u32 = 256 << 20;

#[derive(Debug, Clone)]
pub struct Entry {
    pub name: String,
    pub is_dir: bool,
    sector: u32,
    size: u32,
}

pub struct Iso {
    file: File,
    pub label: String,
    root: Entry,
    joliet: bool,
}

impl Iso {
    pub fn open(path: &Path) -> Result<Self> {
        let mut file = File::open(path).with_context(|| format!("opening {}", path.display()))?;
        let mut sector = [0u8; SECTOR as usize];
        let mut found: Option<(String, Entry)> = None;
        for index in 16..64 {
            file.seek(SeekFrom::Start(index * SECTOR))?;
            if file.read_exact(&mut sector).is_err() || &sector[1..6] != b"CD001" {
                break;
            }
            match sector[0] {
                1 => {
                    let label = String::from_utf8_lossy(&sector[40..72]).trim().to_owned();
                    found = Some((label, root_entry(&sector)));
                }
                // A supplementary descriptor with a UCS-2 escape sequence holds the Joliet tree.
                2 if sector[88..91].starts_with(b"%/") => {
                    let root = root_entry(&sector);
                    let label = found.map(|(l, _)| l).unwrap_or_default();
                    return Ok(Self { file, label, root, joliet: true });
                }
                255 => break,
                _ => {}
            }
        }
        match found {
            Some((label, root)) => Ok(Self { file, label, root, joliet: false }),
            None => bail!("'{}' is not a disc image.", path.display()),
        }
    }

    fn extent(&mut self, entry: &Entry) -> Result<Vec<u8>> {
        if entry.size > MAX_EXTENT {
            bail!("'{}' is too large", entry.name);
        }
        self.file.seek(SeekFrom::Start(entry.sector as u64 * SECTOR))?;
        let mut bytes = Vec::new();
        (&mut self.file).take(entry.size as u64).read_to_end(&mut bytes)?;
        if bytes.len() != entry.size as usize {
            bail!("the disc image is truncated");
        }
        Ok(bytes)
    }

    fn list(&mut self, dir: &Entry) -> Result<Vec<Entry>> {
        let bytes = self.extent(dir)?;
        let mut entries = Vec::new();
        let mut at = 0;
        while at < bytes.len() {
            let len = bytes[at] as usize;
            if len == 0 {
                // Records never cross a sector; the rest of this one is padding.
                at = (at / SECTOR as usize + 1) * SECTOR as usize;
                continue;
            }
            let Some(record) = bytes.get(at..at + len).filter(|r| r.len() >= 34) else { break };
            at += len;
            let Some(raw) = record.get(33..33 + record[32] as usize) else { continue };
            if raw == [0] || raw == [1] {
                continue;
            }
            let mut name = if self.joliet {
                let units: Vec<u16> = raw.as_chunks().0.iter().map(|c| u16::from_be_bytes(*c)).collect();
                String::from_utf16_lossy(&units)
            } else {
                String::from_utf8_lossy(raw).into_owned()
            };
            if let Some((base, _version)) = name.rsplit_once(';') {
                name.truncate(base.len());
            }
            if name.ends_with('.') {
                name.pop();
            }
            entries.push(record_entry(record, name));
        }
        Ok(entries)
    }

    /// Looks a path such as `NetKVM/w11/ARM64` up without regard to case.
    pub fn find(&mut self, path: &str) -> Result<Option<Entry>> {
        let mut current = self.root.clone();
        for part in path.split('/').filter(|p| !p.is_empty()) {
            if !current.is_dir {
                return Ok(None);
            }
            match self.list(&current)?.into_iter().find(|e| e.name.eq_ignore_ascii_case(part)) {
                Some(next) => current = next,
                None => return Ok(None),
            }
        }
        Ok(Some(current))
    }

    /// Files directly inside a folder, with their contents. A folder that is missing yields nothing.
    pub fn files_in(&mut self, path: &str) -> Result<Vec<(String, Vec<u8>)>> {
        let Some(dir) = self.find(path)?.filter(|e| e.is_dir) else { return Ok(Vec::new()) };
        let entries = self.list(&dir)?;
        entries.into_iter().filter(|e| !e.is_dir).map(|e| Ok((e.name.clone(), self.extent(&e)?))).collect()
    }
}

fn root_entry(descriptor: &[u8]) -> Entry {
    record_entry(&descriptor[156..190], String::new())
}

fn record_entry(record: &[u8], name: String) -> Entry {
    let number = |at: usize| u32::from_le_bytes(record[at..at + 4].try_into().unwrap());
    Entry { name, is_dir: record[25] & 2 != 0, sector: number(2), size: number(10) }
}

pub fn volume_label(path: &Path) -> Option<String> {
    Iso::open(path).ok().map(|iso| iso.label).filter(|l| !l.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn record(name: &[u8], sector: u32, size: u32, dir: bool) -> Vec<u8> {
        let len = 33 + name.len() + (name.len() + 1) % 2;
        let mut r = vec![0u8; len];
        r[0] = len as u8;
        r[2..6].copy_from_slice(&sector.to_le_bytes());
        r[10..14].copy_from_slice(&size.to_le_bytes());
        r[25] = if dir { 2 } else { 0 };
        r[32] = name.len() as u8;
        r[33..33 + name.len()].copy_from_slice(name);
        r
    }

    fn image() -> Vec<u8> {
        let mut image = vec![0u8; 24 * 2048];
        let mut descriptor = |index: usize, kind: u8, joliet: bool, root: u32| {
            let at = index * 2048;
            image[at] = kind;
            image[at + 1..at + 6].copy_from_slice(b"CD001");
            image[at + 40..at + 72].copy_from_slice(format!("{:<32}", "CCCOMA_A64FRE_EN-US_DV9").as_bytes());
            if joliet {
                image[at + 88..at + 91].copy_from_slice(b"%/E");
            }
            let root = record(&[0], root, 2048, true);
            image[at + 156..at + 156 + root.len()].copy_from_slice(&root);
        };
        descriptor(16, 1, false, 20);
        descriptor(17, 2, true, 21);
        descriptor(18, 255, false, 0);
        let ucs2 = |s: &str| s.encode_utf16().flat_map(u16::to_be_bytes).collect::<Vec<u8>>();
        let mut put = |sector: usize, records: &[Vec<u8>]| {
            let bytes = records.concat();
            image[sector * 2048..sector * 2048 + bytes.len()].copy_from_slice(&bytes);
        };
        put(21, &[record(&[0], 21, 2048, true), record(&[1], 21, 2048, true), record(&ucs2("NetKVM"), 22, 2048, true)]);
        put(22, &[record(&ucs2("netkvm long name.inf;1"), 23, 5, false)]);
        image[23 * 2048..23 * 2048 + 5].copy_from_slice(b"hello");
        image
    }

    #[test]
    fn reads_the_joliet_tree() {
        let path = std::env::temp_dir().join(format!("emupilot-iso-{}.iso", std::process::id()));
        std::fs::write(&path, image()).unwrap();
        let mut iso = Iso::open(&path).unwrap();
        assert_eq!(iso.label, "CCCOMA_A64FRE_EN-US_DV9");
        assert_eq!(iso.files_in("netkvm").unwrap(), [("netkvm long name.inf".to_owned(), b"hello".to_vec())]);
        assert!(iso.files_in("missing").unwrap().is_empty());
        std::fs::write(&path, b"nope").unwrap();
        assert!(Iso::open(&path).is_err());
        std::fs::remove_file(path).unwrap();
    }
}
