//! Instructions in words.
//!
//! QEMU can list code as well, but not every build of it has a disassembler, and it only sees what a processor has mapped
//! right now. This reads the memory and does the rest here, so it also shows other programs, and nothing has to stop.

use std::fmt::Write;

use anyhow::{Result, ensure};
use iced_x86::{Decoder, DecoderError, DecoderOptions, Formatter, GasFormatter, OpKind};
use yaxpeax_arch::{Decoder as _, U8Reader};
use yaxpeax_arm::armv8::a64::{InstDecoder, Opcode, Operand};

use super::extract::{Eyes, programs};
use super::{Hardware, Registers, Space};
use crate::model::Arch;

/// The most that one list has.
const MOST: u32 = 2000;
/// No instruction of a PC is longer.
const LONGEST: usize = 15;

/// An instruction as it is in memory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Instruction {
    pub address: u64,
    pub bytes: Vec<u8>,
    /// `ldr x2, [x19, #0x10]`, or `.inst` and `.byte` for what nobody knows.
    pub text: String,
    /// The address that is in it, where it goes or what it is about.
    pub target: Option<u64>,
}

impl Instruction {
    /// Address of what comes after it.
    pub fn end(&self) -> u64 {
        self.address.wrapping_add(self.bytes.len() as u64)
    }

    /// `0xffff800081000000:  f9400a62  ldr      x2, [x19, #0x10]`
    fn line(&self, arch: Arch) -> String {
        let bytes = match (arch, &self.bytes[..]) {
            (Arch::Aarch64, [a, b, c, d]) => format!("{:08x}", u32::from_le_bytes([*a, *b, *c, *d])),
            (_, bytes) => format!("{:<23}", bytes.iter().map(|b| format!("{b:02x}")).collect::<Vec<_>>().join(" ")),
        };
        let (name, rest) = self.text.split_once(' ').unwrap_or((&self.text, ""));
        format!("{:#x}:  {bytes}  {name:<8} {rest}", self.address).trim_end().to_owned()
    }
}

impl Registers {
    /// How many bits code has that a PC runs now.
    pub(super) fn code_width(&self) -> u32 {
        const LONG: u64 = 1 << 21;
        const BIG: u64 = 1 << 22;
        let line = self.text.lines().find(|l| l.starts_with("CS")).and_then(|l| l.split('=').nth(1));
        let flags = line.and_then(|l| u64::from_str_radix(l.split_whitespace().nth(3)?, 16).ok()).unwrap_or(0);
        let is_long = self.get("EFER").unwrap_or(0) >> 10 & 1 == 1;
        if is_long && flags & LONG != 0 {
            64
        } else if flags & BIG != 0 {
            32
        } else {
            16
        }
    }
}

impl Hardware {
    /// `count` instructions, or fewer if memory ends before that.
    pub fn instructions(&self, space: Space, address: u64, count: u32) -> Result<Vec<Instruction>> {
        ensure!((1..=MOST).contains(&count), "List between 1 and {MOST} instructions.");
        if let Space::Virtual { cpu, .. } = space {
            self.check_cpu(cpu)?;
        }
        let count = count as usize;
        let mut all = match self.arch {
            Arch::Aarch64 => of_arm(&self.glance(space, address & !3, count * 4)?.bytes, address & !3),
            Arch::X86_64 => {
                let bytes = self.glance(space, address, count * LONGEST)?.bytes;
                of_pc(&bytes, address, self.code_width(space, address)?, count)
            }
        };
        all.truncate(count);
        ensure!(!all.is_empty(), "No instructions are at {address:#x}. It may be a device.");
        Ok(all)
    }

    /// Up to `count` instructions that end where `address` is. Those of PCs have different lengths, so these are only
    /// the most likely ones, and none if nothing fits.
    pub fn instructions_before(&self, space: Space, address: u64, count: u32) -> Vec<Instruction> {
        let is_arm = self.arch == Arch::Aarch64;
        let address = if is_arm { address & !3 } else { address };
        let far = address.saturating_sub(count.min(MOST) as u64 * if is_arm { 4 } else { 8 });
        // What is before the page may not be there.
        let read = |start: u64| {
            let bytes = self.glance(space, start, (address - start) as usize).ok()?.bytes;
            (start < address && bytes.len() as u64 == address - start).then_some((start, bytes))
        };
        let Some((start, bytes)) = read(far).or_else(|| read(far.max(address & !0xFFF))) else { return Vec::new() };
        let mut all = if is_arm {
            of_arm(&bytes, start)
        } else {
            let Ok(width) = self.code_width(space, address) else { return Vec::new() };
            leading_to(&bytes, start, width)
        };
        all.split_off(all.len().saturating_sub(count as usize))
    }

    /// The same as text, with the names of the addresses that were taught.
    pub fn disassemble(&self, space: Space, address: u64, count: u32) -> Result<String> {
        Ok(self.listing(&self.instructions(space, address, count)?))
    }

    pub(super) fn listing(&self, instructions: &[Instruction]) -> String {
        let mut text = String::new();
        for instruction in instructions {
            text += &instruction.line(self.arch);
            if let Some(name) = instruction.target.and_then(|target| self.symbol_at(target)) {
                let _ = write!(text, "  <{name}>");
            }
            text.push('\n');
        }
        text
    }

    /// How many bits the code at an address has, which only PCs have to know.
    fn code_width(&self, space: Space, address: u64) -> Result<u32> {
        let cpu = if let Space::Virtual { cpu, .. } = space { cpu } else { 0 };
        let width = self.registers(cpu)?.code_width();
        if width == 16 || space == Space::Physical {
            return Ok(width);
        }
        if address >> 32 != 0 {
            return Ok(64);
        }
        // Systems with 64 bits also run programs with 32, and the processor may be busy with either of them.
        let eyes = Eyes::new(self, space, address)?;
        let program = programs::around(&eyes.source(), address);
        Ok(program.and_then(|p| p.pointer).map_or(width, |bytes| bytes as u32 * 8))
    }
}

/// Its decoder writes `$+0x8` for an address, which is of no use to anybody without the one it counts from.
fn of_arm(bytes: &[u8], start: u64) -> Vec<Instruction> {
    let words = bytes.as_chunks::<4>().0.iter().zip((0..).map(|i| start.wrapping_add(i * 4)));
    let decoder = InstDecoder::default();
    let read = |(bytes, address): (&[u8; 4], u64)| {
        let word = u32::from_le_bytes(*bytes);
        let (text, target) = match system(word) {
            Some(text) => (text, None),
            None => match decoder.decode(&mut U8Reader::new(bytes)) {
                Ok(found) => {
                    let offset = found.operands.iter().find_map(|operand| match operand {
                        Operand::PCOffset(offset) => Some(*offset),
                        _ => None,
                    });
                    let from = if found.opcode == Opcode::ADRP { address & !0xFFF } else { address };
                    let target = offset.map(|offset| from.wrapping_add_signed(offset));
                    let text = found.to_string();
                    let text = match (text.split_once('$'), target) {
                        (Some((before, _)), Some(target)) => format!("{before}{target:#x}"),
                        _ => text,
                    };
                    (text, target)
                }
                // Mostly vectors of a length that is not fixed, or no code at all.
                Err(_) => (format!(".inst {word:#010x}"), None),
            },
        };
        Instruction { address, bytes: bytes.to_vec(), text, target }
    };
    words.map(read).collect()
}

/// Instructions about the processor itself, which have names for its registers.
fn system(word: u32) -> Option<String> {
    if word >> 22 != 0b11_0101_0100 {
        return None;
    }
    let other = |word| {
        let text = disarm64::decoder_system::decode(word)?.to_string();
        Some(text.split_whitespace().collect::<Vec<_>>().join(" "))
    };
    maintenance(word).or_else(|| other(word))
}

/// Those that look after caches and the memory of page tables. They all are a `sys` with other numbers.
fn maintenance(word: u32) -> Option<String> {
    if word & 0xFFF8_0000 != 0xD508_0000 {
        return None;
    }
    let part = |from: u32, bits: u32| word >> from & ((1 << bits) - 1);
    let (op1, n, m, op2, register) = (part(16, 3), part(12, 4), part(8, 4), part(5, 3), part(0, 5));
    let name = match (op1, n, m, op2) {
        (0, 7, 1, 0) => "ic ialluis",
        (0, 7, 5, 0) => "ic iallu",
        (3, 7, 5, 1) => "ic ivau",
        (0, 7, 6, 1) => "dc ivac",
        (0, 7, 6, 2) => "dc isw",
        (0, 7, 10, 2) => "dc csw",
        (0, 7, 14, 2) => "dc cisw",
        (3, 7, 4, 1) => "dc zva",
        (3, 7, 10, 1) => "dc cvac",
        (3, 7, 11, 1) => "dc cvau",
        (3, 7, 12, 1) => "dc cvap",
        (3, 7, 14, 1) => "dc civac",
        (0, 7, 8, 0) => "at s1e1r",
        (0, 7, 8, 1) => "at s1e1w",
        (0, 7, 8, 2) => "at s1e0r",
        (0, 7, 8, 3) => "at s1e0w",
        (4, 7, 8, 0) => "at s1e2r",
        (4, 7, 8, 1) => "at s1e2w",
        (4, 7, 8, 4) => "at s12e1r",
        (4, 7, 8, 5) => "at s12e1w",
        (_, 8, ..) => return forgets(op1, m, op2, register),
        _ => return None,
    };
    Some(with_register(name.into(), register))
}

/// What makes a processor forget translations of addresses, on its own or on several.
fn forgets(op1: u32, m: u32, op2: u32, register: u32) -> Option<String> {
    let (is_range, who) = match m {
        1 => (false, "os"),
        2 => (true, "is"),
        3 => (false, "is"),
        5 => (true, "os"),
        6 => (true, ""),
        7 => (false, ""),
        _ => return None,
    };
    let level = match op1 {
        0 => 1,
        4 => 2,
        6 => 3,
        _ => return None,
    };
    let what = match (level, op2) {
        (_, 0) if !is_range && level > 1 => format!("alle{level}"),
        (1, 0) if !is_range => "vmalle1".into(),
        (_, 1) => format!("vae{level}"),
        (1, 2) if !is_range => "aside1".into(),
        (1, 3) => "vaae1".into(),
        (2, 4) if !is_range => "alle1".into(),
        (_, 5) => format!("vale{level}"),
        (2, 6) if !is_range => "vmalls12e1".into(),
        (1, 7) => "vaale1".into(),
        _ => return None,
    };
    Some(with_register(format!("tlbi {}{what}{who}", if is_range { "r" } else { "" }), register))
}

fn with_register(name: String, register: u32) -> String {
    if register == 31 { name } else { format!("{name}, x{register}") }
}

/// The instructions of a PC that end where the bytes do. Wherever one begins to read, the right ones are mostly found
/// after a few, so the first bytes are tried until the last instruction ends in the right place.
fn leading_to(bytes: &[u8], start: u64, width: u32) -> Vec<Instruction> {
    let from = |skip: usize| of_pc(&bytes[skip..], start + skip as u64, width, usize::MAX);
    let end = start + bytes.len() as u64;
    let fits = |all: &Vec<Instruction>| all.last().is_some_and(|last| last.end() == end);
    let ways = (0..bytes.len().min(LONGEST)).map(from).filter(fits);
    // Bytes that are no instruction say that it is the wrong way, unless they are the same in all.
    ways.min_by_key(|all| all.iter().filter(|i| i.text.starts_with(".byte")).count()).unwrap_or_default()
}

fn of_pc(bytes: &[u8], start: u64, width: u32, count: usize) -> Vec<Instruction> {
    let mut decoder = Decoder::with_ip(width, bytes, start, DecoderOptions::NONE);
    let mut formatter = GasFormatter::new();
    let options = formatter.options_mut();
    options.set_uppercase_hex(false);
    options.set_space_after_operand_separator(true);
    options.set_branch_leading_zeros(false);
    options.set_small_hex_numbers_in_decimal(false);
    let mut all = Vec::new();
    while decoder.can_decode() && all.len() < count {
        let at = decoder.position();
        let found = decoder.decode();
        if decoder.last_error() == DecoderError::NoMoreBytes {
            // It goes on in memory that is not there.
            break;
        }
        let address = found.ip();
        if found.is_invalid() {
            // What comes next may well be code again.
            let byte = bytes[at];
            all.push(Instruction { address, bytes: vec![byte], text: format!(".byte {byte:#04x}"), target: None });
            let _ = decoder.set_position(at + 1);
            decoder.set_ip(address.wrapping_add(1));
            continue;
        }
        let mut text = String::new();
        formatter.format(&found, &mut text);
        let is_near = |kind| matches!(kind, OpKind::NearBranch16 | OpKind::NearBranch32 | OpKind::NearBranch64);
        let target = if found.op_count() > 0 && is_near(found.op0_kind()) {
            Some(found.near_branch_target())
        } else {
            found.is_ip_rel_memory_operand().then(|| found.ip_rel_memory_address())
        };
        all.push(Instruction { address, bytes: bytes[at..decoder.position()].to_vec(), text, target });
    }
    all
}

#[cfg(test)]
mod tests {
    use super::*;

    fn arm(words: &[u32], start: u64) -> Vec<(String, Option<u64>)> {
        let bytes: Vec<u8> = words.iter().flat_map(|word| word.to_le_bytes()).collect();
        of_arm(&bytes, start).into_iter().map(|i| (i.text, i.target)).collect()
    }

    #[test]
    fn arm_code_is_read_with_the_addresses_it_leads_to() {
        let start = 0xffff_8000_8100_0000;
        let code = [0xf940_0a62, 0x5400_0041, 0x97ff_ffff, 0x9000_0100, 0x3500_0040, 0xd65f_03c0, 0x04a1_0000];
        assert_eq!(
            arm(&code, start),
            [
                ("ldr x2, [x19, #0x10]".into(), None),
                ("b.ne 0xffff80008100000c".into(), Some(start + 0xC)),
                ("bl 0xffff800081000004".into(), Some(start + 4)),
                ("adrp x0, 0xffff800081020000".into(), Some(start + 0x2_0000)),
                ("cbnz w0, 0xffff800081000018".into(), Some(start + 0x18)),
                ("ret".into(), None),
                // Vectors without a fixed length are not known.
                (".inst 0x04a10000".into(), None),
            ]
        );
    }

    #[test]
    fn registers_and_caches_of_arm_processors_have_names() {
        let says = |word: u32| arm(&[word], 0).remove(0).0;
        for (word, text) in [
            (0xd538_1000, "mrs x0, sctlr_el1"),
            (0xd518_2020, "msr ttbr1_el1, x0"),
            (0xd503_201f, "nop"),
            (0xd503_207f, "wfi"),
            (0xd503_233f, "paciasp"),
            (0xd503_3fdf, "isb"),
            (0xd508_711f, "ic ialluis"),
            (0xd508_7620, "dc ivac, x0"),
            (0xd50b_7423, "dc zva, x3"),
            (0xd508_7800, "at s1e1r, x0"),
            (0xd508_831f, "tlbi vmalle1is"),
            (0xd508_8320, "tlbi vae1is, x0"),
            (0xd508_8220, "tlbi rvae1is, x0"),
            (0xd50c_871f, "tlbi alle2"),
        ] {
            assert_eq!(says(word), text, "{word:#x}");
        }
    }

    #[test]
    fn code_of_pcs_is_read_as_wide_as_it_is() {
        let texts = |bytes: &[u8], width| -> Vec<_> {
            of_pc(bytes, 0x1000, width, 10).into_iter().map(|i| (i.address, i.text, i.target)).collect()
        };
        assert_eq!(
            texts(&[0x48, 0x8b, 0x05, 0x10, 0, 0, 0, 0xe8, 0xf4, 0xff, 0xff, 0xff, 0x74, 0x02, 0xf4], 64),
            [
                (0x1000, "mov 0x1017, %rax".into(), Some(0x1017)),
                (0x1007, "call 0x1000".into(), Some(0x1000)),
                (0x100C, "je 0x1010".into(), Some(0x1010)),
                (0x100E, "hlt".into(), None),
            ]
        );
        // The same bytes are something else to a processor with other addresses.
        let bytes = [0xb8, 0x34, 0x12, 0x90, 0x90];
        assert_eq!(texts(&bytes, 32), [(0x1000, "mov $0x90901234, %eax".into(), None)]);
        assert_eq!(texts(&bytes, 16)[0], (0x1000, "mov $0x1234, %ax".into(), None));
        // One that is cut off is left out, and one that does not exist is shown as it is.
        assert_eq!(texts(&[0x90, 0x48, 0x8b], 64).len(), 1);
        let other = [(0x1000, ".byte 0x06".into(), None), (0x1001, "nop".into(), None)];
        assert_eq!(texts(&[0x06, 0x90], 64), other);
    }

    #[test]
    fn code_is_read_backwards_to_where_it_ends() {
        // mov 0x10(%rip), %rax; push %rbp; mov %rsp, %rbp; nop, of which the first is cut.
        let bytes = [0x05, 0x10, 0, 0, 0, 0x55, 0x48, 0x89, 0xe5, 0x90];
        let all = leading_to(&bytes, 0x1000, 64);
        let last: Vec<_> = all.iter().rev().take(3).map(|i| (i.address, &i.text[..])).collect();
        assert_eq!(last, [(0x1009, "nop"), (0x1006, "mov %rsp, %rbp"), (0x1005, "push %rbp")]);
        assert_eq!(all.last().unwrap().end(), 0x100A);
        assert!(leading_to(&[], 0x1000, 64).is_empty());
    }

    #[test]
    fn lines_have_the_address_and_the_bytes() {
        let arm = Instruction {
            address: 0xffff_8000_8100_0000,
            bytes: vec![0x62, 0x0a, 0x40, 0xf9],
            text: "ldr x2, [x19, #0x10]".into(),
            target: None,
        };
        assert_eq!(arm.line(Arch::Aarch64), "0xffff800081000000:  f9400a62  ldr      x2, [x19, #0x10]");
        assert_eq!(arm.end(), 0xffff_8000_8100_0004);
        let pc = Instruction { address: 0x1000, bytes: vec![0xf4], text: "hlt".into(), target: None };
        assert_eq!(pc.line(Arch::X86_64), format!("0x1000:  {:<23}  hlt", "f4"));
    }

    #[test]
    fn the_code_segment_says_how_wide_code_is() {
        let of = |cs: &str, efer: u64| {
            let text = format!("EAX=0\nES =0010 0 ffffffff 00cf9300\nCS ={cs} DPL=0\n");
            Registers { text, values: vec![("EFER".into(), efer)] }.code_width()
        };
        assert_eq!(of("0010 0000000000000000 ffffffff 00af9b00", 0xD01), 64);
        assert_eq!(of("0023 0000000000000000 ffffffff 00cffb00", 0xD01), 32);
        assert_eq!(of("0008 00000000 ffffffff 00cf9b00", 0), 32);
        assert_eq!(of("f000 000f0000 0000ffff 00009b00", 0), 16);
    }
}
