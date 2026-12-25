//! TempleOS has one address space, in which every address is where it says, and tasks that share it.

use anyhow::Result;

use super::super::atlas::Atlas;
use super::super::{Hardware, Space};
use super::Running;

pub const NAME: &str = "TempleOS";
/// Every task begins with its own address, followed by this.
const SIGNATURE: &[u8; 4] = b"TskS";
/// How long the record of a task is at most.
const LONGEST: usize = 0x1000;

pub fn programs(hardware: &Hardware, _: &Atlas) -> Result<Vec<Running>> {
    let eyes = super::eyes(hardware, Space::Physical, 0)?;
    let source = eyes.source();
    let mut found = Vec::new();
    for at in hardware.search(SIGNATURE, 0..u64::MAX, 1 << 16)? {
        let Some(start) = at.checked_sub(8).filter(|s| source.number(*s, 8) == Some(*s)) else { continue };
        let name = title(&source.known(start, LONGEST).0).unwrap_or_else(|| "Task".into());
        let space = Space::Virtual { cpu: 0, table: None };
        found.push(Running { record: Some(start), ..Running::new(name, space) });
    }
    Ok(found)
}

/// The first text in a task is the title of its window. Everything before that is numbers and addresses.
fn title(record: &[u8]) -> Option<String> {
    const LETTERS: usize = 60;
    let mut texts = (16..record.len()).step_by(8).filter_map(|at| {
        let text = record[at..].split(|b| *b == 0).next()?;
        (text.len() >= 4 && text.iter().all(|b| (0x20..0x7F).contains(b))).then_some(text)
    });
    Some(String::from_utf8_lossy(texts.next()?).trim().chars().take(LETTERS).collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_task_is_called_what_its_window_says() {
        let mut record = vec![0; LONGEST];
        record[..8].copy_from_slice(&0x3BF8_BA28u64.to_le_bytes());
        record[8..12].copy_from_slice(SIGNATURE);
        record[0x1C8..0x1D1].copy_from_slice(b"Idle Task");
        record[0x300..0x318].copy_from_slice(b"&SrvTaskCon+0x0081 KMain");
        assert_eq!(title(&record).unwrap(), "Idle Task", "what comes later is left over from its work");
        assert_eq!(title(&[0; LONGEST]), None);
    }
}
