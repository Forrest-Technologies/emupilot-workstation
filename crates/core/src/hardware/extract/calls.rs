//! Calls to libraries that somebody has disguised. A protector does not leave the addresses of library functions in
//! a program. It puts others there, of code that goes to the function in the end, after any number of detours.
//!
//! This walks such a detour until it arrives, whatever it looks like, so it needs no list of protectors. The guest
//! does not run any of it: the instructions are followed here, and what they write stays here too.

use std::collections::{HashMap, HashSet};

use iced_x86::{ConditionCode, Decoder, DecoderOptions, Instruction, Mnemonic, OpKind, Register};

use super::source::Source;

/// Detours that are longer are not walked to the end. Those that interpret code of their own take some thousand steps.
const MOST_STEPS: usize = 200_000;
/// Some protectors run the first instructions of a function themselves and go to those behind them.
const MOST_SKIPPED: u64 = 32;
/// The longest instruction.
const LONGEST: usize = 15;
/// Around the top of the stack, as far as a detour uses it.
const STACK: u64 = 0x1_0000;

/// A place in code that leaves it by an address the code itself does not hold.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Way {
    /// By way of a slot in memory that has the address.
    Slot(u64),
    /// Right there.
    Direct(u64),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Site {
    pub at: u64,
    pub way: Way,
    /// It comes back.
    pub is_call: bool,
}

impl Site {
    pub fn length(&self) -> u64 {
        if matches!(self.way, Way::Slot(_)) { 6 } else { 5 }
    }

    pub fn next(&self) -> u64 {
        self.at + self.length()
    }
}

/// All places in `code`, which is at `start`, that can be calls and jumps to somewhere else. Some of them are not
/// code at all, which only shows when somebody follows them.
pub fn sites(code: &[u8], start: u64, is_wide: bool) -> impl Iterator<Item = Site> + '_ {
    let number = |i: usize| Some(i32::from_le_bytes(code.get(i..i + 4)?.try_into().ok()?));
    (0..code.len()).filter_map(move |i| {
        let at = start + i as u64;
        let within = |a: u64| if is_wide { a } else { a & 0xFFFF_FFFF };
        let (way, is_call) = match (code[i], code.get(i + 1)?) {
            (0xFF, kind @ (0x15 | 0x25)) => {
                let value = number(i + 2)?;
                let slot = if is_wide { (at + 6).wrapping_add_signed(value.into()) } else { value as u32 as u64 };
                (Way::Slot(slot), *kind == 0x15)
            }
            (kind @ (0xE8 | 0xE9), _) => {
                (Way::Direct(within((at + 5).wrapping_add_signed(number(i + 1)?.into()))), kind == 0xE8)
            }
            _ => return None,
        };
        Some(Site { at, way, is_call })
    })
}

/// Where an unpacker can leave for the program: the addresses in `own` to which its `code` jumps, and that are not in
/// this code itself.
pub fn exits(code: &[u8], start: u64, is_wide: bool, own: std::ops::Range<u64>) -> Vec<u64> {
    let here = start..start + code.len() as u64;
    let targets = sites(code, start, is_wide).filter_map(|site| match site.way {
        Way::Direct(to) if !site.is_call && own.contains(&to) && !here.contains(&to) => Some(to),
        _ => None,
    });
    targets.collect::<std::collections::BTreeSet<_>>().into_iter().collect()
}

/// How many functions of others the program `own` calls through places that hold their addresses, from the code at
/// `start`. A program has more of them than an unpacker needs.
pub fn outward(source: &Source, start: u64, length: u64, own: std::ops::Range<u64>, pointer: usize) -> usize {
    const MOST: u64 = 16 << 20;
    let code = source.known(start, length.min(MOST) as usize).0;
    let slots: HashSet<u64> = sites(&code, start, pointer == 8)
        .filter_map(|site| match site.way {
            Way::Slot(slot) if own.contains(&slot) => Some(slot),
            _ => None,
        })
        .collect();
    let leads_out = |slot: &&u64| {
        source.number(**slot, pointer).is_some_and(|to| to != 0 && !own.contains(&to) && source.is_code(to))
    };
    slots.iter().filter(leads_out).count()
}

/// Functions in `code`, which is at `start`, of which nothing is left but the way into another section: where each
/// one is, and which section that is.
pub fn replaced(code: &[u8], start: u64, is_wide: bool, sections: &[(String, u64, u64)]) -> Vec<(u64, String)> {
    let has_gap = |at: usize| at == 0 || matches!(code[at - 1], 0xCC | 0xC3 | 0x90 | 0);
    let begin = |site: &Site| {
        let at = (site.at - start) as usize;
        match site.is_call {
            false => has_gap(at).then_some(at),
            // A number says what to interpret.
            true => at.checked_sub(5).filter(|at| code[*at] == 0x68 && has_gap(*at)),
        }
    };
    let home = start..start + code.len() as u64;
    let found = sites(code, start, is_wide).filter_map(|site| {
        let Way::Direct(to) = site.way else { return None };
        let section = sections.iter().find(|(_, at, size)| (*at..at + size).contains(&to))?;
        let at = begin(&site).filter(|_| !home.contains(&to))?;
        Some((start + at as u64, section.0.clone()))
    });
    found.collect()
}

/// Where a detour has arrived.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Arrival {
    pub function: u64,
    /// Where the function is going to return to.
    pub returns: u64,
    /// On the way, nothing was done but going there.
    pub is_plain: bool,
}

struct Flags {
    carry: bool,
    parity: bool,
    zero: bool,
    sign: bool,
    overflow: bool,
}

/// Follows instructions without anybody noticing.
struct Walker<'s, 'a> {
    source: &'s Source<'a>,
    is_wide: bool,
    registers: [u64; 16],
    flags: Flags,
    next: u64,
    /// What was written on the way.
    written: HashMap<u64, u8>,
    /// Where the stack was at first.
    top: u64,
    /// Something outside of the stack was changed.
    has_changed: bool,
}

fn mask(width: usize) -> u64 {
    if width >= 8 { u64::MAX } else { (1 << (width * 8)) - 1 }
}

fn sign(value: u64, width: usize) -> bool {
    value >> (width * 8 - 1) & 1 == 1
}

fn extend(value: u64, width: usize) -> u64 {
    if sign(value, width) { value | !mask(width) } else { value & mask(width) }
}

impl<'s, 'a> Walker<'s, 'a> {
    fn new(source: &'s Source<'a>, from: u64, returns: u64, is_wide: bool) -> Self {
        // Nothing is there in any program. What is in the registers matters to nobody but has to stay.
        let top = if is_wide { 0x0000_6FED_CBA0_8000 } else { 0xFFE0_8000 };
        let mut registers =
            std::array::from_fn(|i| if is_wide { 0x5EED_0000_0000 } else { 0xF00D_0000 } + i as u64 * 0x101);
        registers[4] = top;
        let flags = Flags { carry: false, parity: true, zero: true, sign: false, overflow: false };
        let mut walker =
            Self { source, is_wide, registers, flags, next: from, written: HashMap::new(), top, has_changed: false };
        walker.write(top, walker.pointer(), returns);
        walker
    }

    fn pointer(&self) -> usize {
        if self.is_wide { 8 } else { 4 }
    }

    fn is_stack(&self, address: u64) -> bool {
        (self.top - STACK..self.top + STACK).contains(&address)
    }

    fn read(&self, address: u64, width: usize) -> Option<u64> {
        (0..width as u64).rev().try_fold(0u64, |sum, i| {
            let at = address.wrapping_add(i);
            let byte = match self.written.get(&at) {
                Some(byte) => *byte,
                // Whatever the caller has there.
                None if self.is_stack(at) => at as u8 ^ 0xA5,
                None => self.source.number(at, 1)? as u8,
            };
            Some(sum << 8 | byte as u64)
        })
    }

    fn write(&mut self, address: u64, width: usize, value: u64) {
        for i in 0..width {
            self.written.insert(address.wrapping_add(i as u64), (value >> (i * 8)) as u8);
        }
        // What is above the place for the return belongs to the caller.
        self.has_changed |= !self.is_stack(address) || address >= self.top + self.pointer() as u64;
    }

    fn register(&self, register: Register) -> Option<u64> {
        let full = register.full_register();
        if full == Register::RIP {
            return Some(self.next);
        }
        if !full.is_gpr64() {
            return None;
        }
        let value = self.registers[full.number()];
        let is_high = (Register::AH..=Register::BH).contains(&register);
        Some(if is_high { value >> 8 & 0xFF } else { value & mask(register.size()) })
    }

    fn set_register(&mut self, register: Register, value: u64) -> Option<()> {
        let full = register.full_register();
        if !full.is_gpr64() {
            return None;
        }
        let old = &mut self.registers[full.number()];
        *old = match register.size() {
            _ if (Register::AH..=Register::BH).contains(&register) => *old & !0xFF00 | (value & 0xFF) << 8,
            width @ (1 | 2) => *old & !mask(width) | value & mask(width),
            width => value & mask(width),
        };
        Some(())
    }

    fn address(&self, i: &Instruction, operand: u32) -> Option<u64> {
        let address = i.virtual_address(operand, 0, |register, _, _| match register {
            Register::ES | Register::CS | Register::SS | Register::DS => Some(0),
            // They lead to what a system keeps about a thread.
            Register::FS | Register::GS => None,
            register => self.register(register),
        })?;
        Some(if self.is_wide { address } else { address & 0xFFFF_FFFF })
    }

    fn width(i: &Instruction, operand: u32) -> usize {
        match i.op_kind(operand) {
            OpKind::Register => i.op_register(operand).size(),
            _ => i.memory_size().size(),
        }
    }

    fn get(&self, i: &Instruction, operand: u32) -> Option<u64> {
        match i.op_kind(operand) {
            OpKind::Register => self.register(i.op_register(operand)),
            OpKind::Memory => self.read(self.address(i, operand)?, i.memory_size().size()),
            OpKind::NearBranch16 | OpKind::NearBranch32 | OpKind::NearBranch64 => Some(i.near_branch_target()),
            _ => i.try_immediate(operand).ok(),
        }
    }

    fn set(&mut self, i: &Instruction, operand: u32, value: u64) -> Option<()> {
        match i.op_kind(operand) {
            OpKind::Register => self.set_register(i.op_register(operand), value),
            OpKind::Memory => {
                let address = self.address(i, operand)?;
                self.write(address, i.memory_size().size(), value);
                Some(())
            }
            _ => None,
        }
    }

    fn push(&mut self, value: u64, width: usize) {
        self.registers[4] = self.registers[4].wrapping_sub(width as u64);
        self.write(self.registers[4], width, value);
    }

    fn pop(&mut self, width: usize) -> Option<u64> {
        let value = self.read(self.registers[4], width)?;
        self.registers[4] += width as u64;
        Some(value)
    }

    /// The flags that every result sets.
    fn mark(&mut self, result: u64, width: usize) {
        self.flags.zero = result & mask(width) == 0;
        self.flags.sign = sign(result, width);
        self.flags.parity = (result as u8).count_ones().is_multiple_of(2);
    }

    fn logic(&mut self, result: u64, width: usize) -> u64 {
        self.mark(result, width);
        (self.flags.carry, self.flags.overflow) = (false, false);
        result
    }

    fn add(&mut self, a: u64, b: u64, carry: bool, width: usize) -> u64 {
        let (a, b) = (a & mask(width), b & mask(width));
        let sum = a as u128 + b as u128 + carry as u128;
        let result = sum as u64 & mask(width);
        self.mark(result, width);
        self.flags.carry = sum > mask(width) as u128;
        self.flags.overflow = sign((a ^ result) & (b ^ result), width);
        result
    }

    fn subtract(&mut self, a: u64, b: u64, borrow: bool, width: usize) -> u64 {
        let (a, b) = (a & mask(width), b & mask(width));
        let result = a.wrapping_sub(b).wrapping_sub(borrow as u64) & mask(width);
        self.mark(result, width);
        self.flags.carry = (a as u128) < b as u128 + borrow as u128;
        self.flags.overflow = sign((a ^ b) & (a ^ result), width);
        result
    }

    fn shift(&mut self, kind: Mnemonic, value: u64, by: u64, width: usize) -> u64 {
        let bits = width as u32 * 8;
        let by = by as u32 & if width == 8 { 63 } else { 31 };
        if by == 0 {
            return value;
        }
        let mut value = value & mask(width);
        let before = value;
        // One bit at a time is what all of them have in common.
        for _ in 0..by {
            let (low, high) = (value & 1, value >> (bits - 1) & 1);
            let carry = self.flags.carry as u64;
            let (next, out) = match kind {
                Mnemonic::Shl | Mnemonic::Sal => (value << 1, high),
                Mnemonic::Rol => (value << 1 | high, high),
                Mnemonic::Rcl => (value << 1 | carry, high),
                Mnemonic::Shr => (value >> 1, low),
                Mnemonic::Sar => (value >> 1 | high << (bits - 1), low),
                Mnemonic::Ror => (value >> 1 | low << (bits - 1), low),
                _ => (value >> 1 | carry << (bits - 1), low),
            };
            self.flags.carry = out == 1;
            self.flags.overflow = (next ^ value) >> (bits - 1) & 1 == 1;
            value = next & mask(width);
        }
        if matches!(kind, Mnemonic::Shl | Mnemonic::Sal | Mnemonic::Shr | Mnemonic::Sar) {
            self.mark(value, width);
        }
        if kind == Mnemonic::Shr {
            self.flags.overflow = sign(before, width);
        }
        value
    }

    fn is_met(&self, condition: ConditionCode) -> bool {
        let f = &self.flags;
        match condition {
            ConditionCode::None => true,
            ConditionCode::o => f.overflow,
            ConditionCode::no => !f.overflow,
            ConditionCode::b => f.carry,
            ConditionCode::ae => !f.carry,
            ConditionCode::e => f.zero,
            ConditionCode::ne => !f.zero,
            ConditionCode::be => f.carry || f.zero,
            ConditionCode::a => !f.carry && !f.zero,
            ConditionCode::s => f.sign,
            ConditionCode::ns => !f.sign,
            ConditionCode::p => f.parity,
            ConditionCode::np => !f.parity,
            ConditionCode::l => f.sign != f.overflow,
            ConditionCode::ge => f.sign == f.overflow,
            ConditionCode::le => f.zero || f.sign != f.overflow,
            ConditionCode::g => !f.zero && f.sign == f.overflow,
        }
    }

    fn all_flags(&self) -> u64 {
        let f = &self.flags;
        let set = [(f.carry, 0), (true, 1), (f.parity, 2), (f.zero, 6), (f.sign, 7), (true, 9), (f.overflow, 11)];
        set.iter().filter(|s| s.0).fold(0, |all, s| all | 1 << s.1)
    }

    fn set_flags(&mut self, all: u64) {
        let is = |bit: u32| all >> bit & 1 == 1;
        self.flags = Flags { carry: is(0), parity: is(2), zero: is(6), sign: is(7), overflow: is(11) };
    }

    /// Follows one instruction, or says that it cannot.
    fn step(&mut self) -> Option<()> {
        use Mnemonic as M;
        let (code, _) = self.source.known(self.next, LONGEST);
        let i = Decoder::with_ip(if self.is_wide { 64 } else { 32 }, &code, self.next, DecoderOptions::NONE).decode();
        if i.is_invalid() || i.has_rep_prefix() && !matches!(i.mnemonic(), M::Ret | M::Pause | M::Nop) {
            return None;
        }
        // Code that was written on the way would have to come from there.
        if self.written.contains_key(&self.next) || !self.source.is_code(self.next) {
            return None;
        }
        self.next = i.next_ip();
        let count = i.op_count();
        let width = if count > 0 { Self::width(&i, 0) } else { 0 };
        let pointer = self.pointer();
        match i.mnemonic() {
            M::Nop | M::Endbr64 | M::Endbr32 | M::Pause | M::Cld | M::Mfence | M::Lfence | M::Sfence => {}
            M::Mov | M::Movzx => self.set(&i, 0, self.get(&i, 1)?)?,
            M::Movsx | M::Movsxd => self.set(&i, 0, extend(self.get(&i, 1)?, Self::width(&i, 1)))?,
            M::Lea => self.set(&i, 0, self.address(&i, 1)?)?,
            M::Push => {
                let width = i.stack_pointer_increment().unsigned_abs() as usize;
                self.push(self.get(&i, 0)?, width);
            }
            M::Pop => {
                let value = self.pop(i.stack_pointer_increment().unsigned_abs() as usize)?;
                self.set(&i, 0, value)?;
            }
            M::Pushfd | M::Pushfq => self.push(self.all_flags(), pointer),
            M::Popfd | M::Popfq => {
                let all = self.pop(pointer)?;
                self.set_flags(all);
            }
            M::Pushad => {
                let old = self.registers;
                old[..8].iter().for_each(|value| self.push(*value, 4));
            }
            M::Popad => {
                for index in (0..8).rev() {
                    let value = self.pop(4)?;
                    if index != 4 {
                        self.registers[index] = value;
                    }
                }
            }
            M::Leave => {
                self.registers[4] = self.registers[5];
                self.registers[5] = self.pop(pointer)?;
            }
            M::Add | M::Adc => {
                let carry = i.mnemonic() == M::Adc && self.flags.carry;
                let result = self.add(self.get(&i, 0)?, self.get(&i, 1)?, carry, width);
                self.set(&i, 0, result)?;
            }
            M::Sub | M::Sbb => {
                let borrow = i.mnemonic() == M::Sbb && self.flags.carry;
                let result = self.subtract(self.get(&i, 0)?, self.get(&i, 1)?, borrow, width);
                self.set(&i, 0, result)?;
            }
            M::Cmp => {
                self.subtract(self.get(&i, 0)?, self.get(&i, 1)?, false, width);
            }
            kind @ (M::Xor | M::And | M::Or | M::Test) => {
                let (a, b) = (self.get(&i, 0)?, self.get(&i, 1)?);
                let result = match kind {
                    M::Xor => a ^ b,
                    M::Or => a | b,
                    _ => a & b,
                };
                let result = self.logic(result, width);
                if kind != M::Test {
                    self.set(&i, 0, result)?;
                }
            }
            kind @ (M::Inc | M::Dec) => {
                let carry = self.flags.carry;
                let value = self.get(&i, 0)?;
                let result = match kind {
                    M::Inc => self.add(value, 1, false, width),
                    _ => self.subtract(value, 1, false, width),
                };
                self.flags.carry = carry;
                self.set(&i, 0, result)?;
            }
            M::Not => self.set(&i, 0, !self.get(&i, 0)?)?,
            M::Neg => {
                let result = self.subtract(0, self.get(&i, 0)?, false, width);
                self.set(&i, 0, result)?;
            }
            kind @ (M::Shl | M::Sal | M::Shr | M::Sar | M::Rol | M::Ror | M::Rcl | M::Rcr) => {
                let result = self.shift(kind, self.get(&i, 0)?, self.get(&i, 1)?, width);
                self.set(&i, 0, result)?;
            }
            kind @ (M::Shld | M::Shrd) => {
                let (bits, by) = (width as u32 * 8, self.get(&i, 2)? as u32 & if width == 8 { 63 } else { 31 });
                let (a, b) = (self.get(&i, 0)? as u128, self.get(&i, 1)? as u128);
                if by > 0 && by <= bits {
                    let (result, out) = match kind {
                        M::Shld => ((a << bits | b) << by >> bits, a >> (bits - by)),
                        _ => ((b << bits | a) >> by, a >> (by - 1)),
                    };
                    let result = self.logic(result as u64 & mask(width), width);
                    self.flags.carry = out & 1 == 1;
                    self.set(&i, 0, result)?;
                }
            }
            M::Bswap => {
                let value = self.get(&i, 0)?;
                self.set(&i, 0, if width == 8 { value.swap_bytes() } else { (value as u32).swap_bytes().into() })?;
            }
            M::Xchg => {
                let (a, b) = (self.get(&i, 0)?, self.get(&i, 1)?);
                // The address of the first can depend on the second.
                self.set(&i, 0, b)?;
                self.set(&i, 1, a)?;
            }
            M::Xadd => {
                let (a, b) = (self.get(&i, 0)?, self.get(&i, 1)?);
                let result = self.add(a, b, false, width);
                self.set(&i, 0, result)?;
                self.set(&i, 1, a)?;
            }
            M::Imul => {
                let by_two =
                    |a: u64, b: u64| (extend(a, width) as i64 as i128).wrapping_mul(extend(b, width) as i64 as i128);
                let product = match count {
                    1 => return None,
                    2 => by_two(self.get(&i, 0)?, self.get(&i, 1)?),
                    _ => by_two(self.get(&i, 1)?, self.get(&i, 2)?),
                };
                let result = product as u64 & mask(width);
                self.mark(result, width);
                self.flags.carry = extend(result, width) as i64 as i128 != product;
                self.flags.overflow = self.flags.carry;
                self.set(&i, 0, result)?;
            }
            M::Mul if width >= 4 => {
                let a = self.registers[0] & mask(width);
                let product = a as u128 * self.get(&i, 0)? as u128;
                self.registers[0] = product as u64 & mask(width);
                self.registers[2] = (product >> (width * 8)) as u64;
                self.flags.carry = self.registers[2] != 0;
                self.flags.overflow = self.flags.carry;
            }
            kind @ (M::Bt | M::Bts | M::Btr | M::Btc) if i.op_kind(0) == OpKind::Register => {
                let (value, bit) = (self.get(&i, 0)?, self.get(&i, 1)? % (width as u64 * 8));
                self.flags.carry = value >> bit & 1 == 1;
                match kind {
                    M::Bts => self.set(&i, 0, value | 1 << bit)?,
                    M::Btr => self.set(&i, 0, value & !(1 << bit))?,
                    M::Btc => self.set(&i, 0, value ^ 1 << bit)?,
                    _ => {}
                }
            }
            M::Cbw => self.set_register(Register::AX, extend(self.registers[0], 1))?,
            M::Cwde => self.set_register(Register::EAX, extend(self.registers[0], 2))?,
            M::Cdqe => self.registers[0] = extend(self.registers[0], 4),
            M::Cwd => self.set_register(Register::DX, if sign(self.registers[0], 2) { u64::MAX } else { 0 })?,
            M::Cdq => self.registers[2] = if sign(self.registers[0], 4) { 0xFFFF_FFFF } else { 0 },
            M::Cqo => self.registers[2] = if sign(self.registers[0], 8) { u64::MAX } else { 0 },
            M::Lahf => self.set_register(Register::AH, self.all_flags() & 0xD7)?,
            M::Sahf => {
                let overflow = self.flags.overflow;
                self.set_flags(self.registers[0] >> 8);
                self.flags.overflow = overflow;
            }
            M::Stc => self.flags.carry = true,
            M::Clc => self.flags.carry = false,
            M::Cmc => self.flags.carry = !self.flags.carry,
            M::Jmp => self.next = self.get(&i, 0)?,
            M::Call => {
                let to = self.get(&i, 0)?;
                self.push(self.next, pointer);
                self.next = to;
            }
            M::Ret => {
                self.next = self.pop(pointer)?;
                if count > 0 {
                    self.registers[4] += self.get(&i, 0)?;
                }
            }
            M::Jrcxz => {
                if self.registers[1] == 0 {
                    self.next = i.near_branch_target();
                }
            }
            _ if i.is_jcc_short_or_near() => {
                if self.is_met(i.condition_code()) {
                    self.next = i.near_branch_target();
                }
            }
            _ if i.condition_code() != ConditionCode::None && count == 1 => {
                self.set(&i, 0, self.is_met(i.condition_code()).into())?;
            }
            _ if i.condition_code() != ConditionCode::None && count == 2 => {
                let value = self.get(&i, if self.is_met(i.condition_code()) { 1 } else { 0 })?;
                self.set(&i, 0, value)?;
            }
            _ => return None,
        }
        Some(())
    }
}

/// Walks from `from` to one of the functions that `is_function` knows. That was reached by a call that would come
/// back to `returns`. Nothing comes out if the way leads elsewhere, ends, or does what cannot be followed.
pub fn follow(
    source: &Source,
    from: u64,
    returns: u64,
    is_wide: bool,
    nearest: impl Fn(u64) -> Option<u64>,
) -> Option<Arrival> {
    let mut walker = Walker::new(source, from, returns, is_wide);
    let before = walker.registers;
    for _ in 0..MOST_STEPS {
        let function = nearest(walker.next).filter(|f| walker.next - f < MOST_SKIPPED);
        if let Some(function) = function {
            let stack = walker.registers[4];
            // What the caller handed over is where the function looks for it.
            let has_skipped = function != walker.next;
            let returns = if has_skipped { returns } else { walker.read(stack, walker.pointer())? };
            if !has_skipped && stack != walker.top {
                // It calls the function for itself, and goes on afterwards.
                return None;
            }
            let kept = |i: &usize| walker.registers[*i] == before[*i];
            // The rest may be used for anything on the way to a function.
            let is_kept = match is_wide {
                true => [1, 2, 3, 5, 6, 7, 8, 9, 12, 13, 14, 15].iter().all(kept),
                false => [3, 5, 6, 7].iter().all(kept),
            };
            return Some(Arrival { function, returns, is_plain: has_skipped || is_kept && !walker.has_changed });
        }
        walker.step()?;
    }
    None
}

#[cfg(test)]
mod tests {
    use super::super::source::tests::of;
    use super::*;

    const LIBRARY: u64 = 0x7FF0_1000;

    fn walk(code: &[u8], is_wide: bool) -> Option<Arrival> {
        let mut memory = code.to_vec();
        memory.resize(0x1000, 0xCC);
        let source = of(vec![(0x50_0000, memory)]);
        follow(&source, 0x50_0000, 0x40_1006, is_wide, |at| (at >= LIBRARY).then_some(LIBRARY))
    }

    #[test]
    fn a_disguised_call_is_followed_to_its_function() {
        let plain = |returns| Some(Arrival { function: LIBRARY, returns, is_plain: true });
        // mov eax, LIBRARY ^ 0x55555555 / xor eax, 0x55555555 / jmp rax
        let hidden = (LIBRARY as u32 ^ 0x5555_5555).to_le_bytes();
        let code = [&[0xB8][..], &hidden, &[0x35, 0x55, 0x55, 0x55, 0x55, 0xFF, 0xE0]].concat();
        assert_eq!(walk(&code, true), plain(0x40_1006));
        assert_eq!(walk(&code, false), plain(0x40_1006));
        // pushfq / call over 4 bytes that hold the address / pop rax / mov eax, [rax] / popfq / push rax / ret
        let code = [&[0x9C, 0xE8, 4, 0, 0, 0][..], &(LIBRARY as u32).to_le_bytes(), &[0x58, 0x8B, 0, 0x9D, 0x50, 0xC3]];
        assert_eq!(walk(&code.concat(), true), plain(0x40_1006));
        // It comes back one byte later, over what is left of the old instruction: inc dword or qword [rsp].
        let code = [&[0xFF, 0x04, 0x24, 0xB8][..], &(LIBRARY as u32).to_le_bytes(), &[0xFF, 0xE0]].concat();
        assert_eq!(walk(&code, false), plain(0x40_1007));
    }

    #[test]
    fn a_function_that_does_more_is_no_disguise() {
        let to = (LIBRARY as u32).to_le_bytes();
        // mov eax, LIBRARY / call rax
        assert_eq!(walk(&[&[0xB8][..], &to, &[0xFF, 0xD0]].concat(), true), None, "it goes on after the call");
        // xor ecx, ecx / mov eax, LIBRARY / jmp rax
        let arrival = walk(&[&[0x31, 0xC9, 0xB8][..], &to, &[0xFF, 0xE0]].concat(), true).unwrap();
        assert!(!arrival.is_plain, "it changes what is handed over");
        assert_eq!(walk(&[0xEB, 0xFE], true), None, "it stays where it is");
        assert_eq!(walk(&[0x0F, 0x05], true), None, "it asks its system for something");
        assert_eq!(walk(&[0xC3], true), None, "it returns");
    }

    #[test]
    fn the_first_instructions_of_a_function_can_be_elsewhere() {
        // mov edi, edi / push ebp / mov ebp, esp / push LIBRARY + 5 / ret
        let code = [&[0x8B, 0xFF, 0x55, 0x8B, 0xEC, 0x68][..], &(LIBRARY as u32 + 5).to_le_bytes(), &[0xC3]].concat();
        assert_eq!(walk(&code, false).map(|a| (a.function, a.returns, a.is_plain)), Some((LIBRARY, 0x40_1006, true)));
    }

    #[test]
    fn numbers_come_out_as_a_processor_makes_them() {
        let source = of(Vec::new());
        let mut w = Walker::new(&source, 0, 0, true);
        assert_eq!((w.add(0xFF, 1, false, 1), w.flags.carry, w.flags.zero, w.flags.overflow), (0, true, true, false));
        assert_eq!((w.add(0x7F, 1, false, 1), w.flags.carry, w.flags.overflow), (0x80, false, true));
        assert_eq!((w.subtract(0, 1, false, 4), w.flags.carry, w.flags.sign), (0xFFFF_FFFF, true, true));
        assert_eq!((w.shift(Mnemonic::Ror, 1, 1, 4), w.flags.carry), (0x8000_0000, true));
        assert_eq!(w.shift(Mnemonic::Rol, 0x1234_5678, 8, 4), 0x3456_7812);
        w.flags.carry = true;
        assert_eq!((w.shift(Mnemonic::Rcr, 0, 1, 1), w.flags.carry), (0x80, false));
        assert_eq!(w.shift(Mnemonic::Sar, 0x80, 7, 1), 0xFF);
    }

    #[test]
    fn calls_to_others_and_functions_that_are_gone_are_counted() {
        // Two calls through the same slot that leads out, one through a slot that does not, and one jump elsewhere.
        let mut code = vec![0xCC; 0x40];
        for (at, slot) in [(0, 0x2000u32), (8, 0x2000), (16, 0x2008)] {
            code[at..at + 2].copy_from_slice(&[0xFF, 0x15]);
            code[at + 2..at + 6].copy_from_slice(&(slot - at as u32 - 6 - 0x1000).to_le_bytes());
        }
        code[0x20..0x25].copy_from_slice(&[0xE9, 0xDB, 0x1F, 0, 0]);
        code[0x28..0x32].copy_from_slice(&[0x68, 1, 2, 3, 4, 0xE8, 0xCE, 0x1F, 0, 0]);
        let slots = [0x9000u64.to_le_bytes(), 0x1000u64.to_le_bytes()].concat();
        let source = of(vec![(0x1000, code.clone()), (0x2000, slots), (0x9000, vec![0xC3])]);
        assert_eq!(outward(&source, 0x1000, 0x40, 0x1000..0x5000, 8), 1);
        let sections = [(".text".to_owned(), 0x1000, 0x40), (".vm".to_owned(), 0x3000, 0x1000)];
        let gone = |at: u64| (at, ".vm".to_owned());
        assert_eq!(replaced(&code, 0x1000, true, &sections), [gone(0x1020), gone(0x1028)]);
    }

    #[test]
    fn an_unpacker_leaves_by_a_jump_into_the_program() {
        // Calls something in the program, jumps back in its own code, to the program and to somebody else.
        let mut code = vec![0xE8, 0xFB, 0x0F, 0xFF, 0xFF, 0xE9, 0xF6, 0xFF, 0xFF, 0xFF];
        code.extend([0xE9, 0xE1, 0x04, 0xFF, 0xFF, 0xE9, 0, 0, 0, 0x10]);
        let own = 0x40_0000..0x42_0000;
        assert_eq!(exits(&code, 0x41_1000, true, own.clone()), [0x40_14F0]);
        assert_eq!(exits(&code, 0x41_1000, false, own), [0x40_14F0]);
    }

    #[test]
    fn places_that_leave_the_code_are_found() {
        let code = [0x90, 0xFF, 0x15, 0x10, 0, 0, 0, 0xE8, 0xFB, 0xFF, 0xFF, 0xFF, 0xE9];
        let site = |at, way, is_call| Site { at, way, is_call };
        let wide: Vec<_> = sites(&code, 0x1000, true).collect();
        assert_eq!(wide, [site(0x1001, Way::Slot(0x1017), true), site(0x1007, Way::Direct(0x1007), true)]);
        assert_eq!(sites(&code, 0x1000, false).next(), Some(site(0x1001, Way::Slot(0x10), true)));
    }
}
