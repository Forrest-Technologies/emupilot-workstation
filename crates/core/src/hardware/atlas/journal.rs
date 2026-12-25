//! Changes: prepared so that they can be looked at first, made while the guest stands still, checked afterwards,
//! written down with who made them and why, and taken back.

use std::time::SystemTime;

use anyhow::{Context, Result, anyhow, bail, ensure};

use super::super::{Hardware, Registers, Slot, Space};
use super::bits::{self, Form};
use super::places::Atlas;
use super::{Part, Site};
use crate::model::Arch;

/// The most that is remembered of what was there before.
const MOST_KEPT: usize = 1 << 20;
/// The most changes that are remembered. The oldest go first.
const MOST_CHANGES: usize = 10_000;

/// Where bytes are, in a way that still means the same later.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(in super::super) enum Home {
    Register {
        cpu: u32,
        name: String,
        width: usize,
    },
    /// Physical addresses, in several parts if it goes across pages.
    Memory(Vec<(u64, usize)>),
    /// The register of a device, which is not read for this.
    Device {
        address: u64,
        width: u8,
    },
    Config {
        slot: Slot,
        offset: u32,
        width: u8,
    },
    Port {
        port: u16,
        width: u8,
    },
    /// An entry of the I/O APIC.
    Route(u32),
}

/// A change that has not been made yet.
#[derive(Debug, Clone)]
pub struct Plan {
    pub path: String,
    /// Value and meaning, as fields have them. Empty if it cannot be known without touching a device.
    pub was: String,
    pub now: String,
    /// What to know before doing it.
    pub risk: String,
    edit: Edit,
}

#[derive(Debug, Clone)]
struct Edit {
    site: Site,
    before: Option<Vec<u8>>,
    after: Vec<u8>,
    mask: Vec<u8>,
}

/// A change that was made.
#[derive(Debug, Clone)]
pub struct Change {
    pub id: u32,
    pub when: SystemTime,
    pub who: String,
    pub why: String,
    pub path: String,
    pub was: String,
    pub now: String,
    /// The change that took it back.
    pub undone_by: Option<u32>,
    edit: Option<Edit>,
}

impl Change {
    pub fn can_undo(&self) -> bool {
        self.undone_by.is_none() && self.edit.as_ref().is_some_and(|e| e.before.is_some())
    }
}

fn masked<'a>(bytes: &'a [u8], mask: &'a [u8]) -> impl Iterator<Item = u8> + 'a {
    bytes.iter().zip(mask).map(|(b, m)| b & m)
}

fn joined((value, meaning): (String, String)) -> String {
    if meaning.is_empty() || meaning == value { value } else { format!("{value} ({meaning})") }
}

/// Bytes in a line, not all of them if there are many.
fn few(bytes: &[u8]) -> String {
    let shown: Vec<_> = bytes.iter().take(16).map(|b| format!("{b:02x}")).collect();
    let rest = if bytes.len() > 16 { format!(" ... ({} bytes)", bytes.len()) } else { String::new() };
    shown.join(" ") + &rest
}

impl Edit {
    fn of(site: &Site, before: Option<Vec<u8>>, length: usize, text: &str, value: Option<u64>) -> Result<Self> {
        let old = before.clone().unwrap_or(vec![0; length]);
        let (after, mask) = match &site.part {
            Part::Text => {
                let plain = text.strip_prefix('"').and_then(|t| t.strip_suffix('"')).unwrap_or(text);
                ensure!(plain.len() <= old.len(), "'{plain}' is too long, there is room for {} bytes.", old.len());
                let mut bytes = plain.as_bytes().to_vec();
                bytes.resize(old.len(), 0);
                (bytes, vec![0xFF; old.len()])
            }
            Part::Bits(pieces, _) => {
                let value = value.context("A number is missing.")?;
                let raw = bits::insert(pieces, super::wide(&old), value).with_context(|| {
                    let most = bits::extract(pieces, u128::MAX);
                    match most.trailing_zeros() {
                        0 => format!("{value:#x} does not fit. The most is {most:#x}."),
                        n => format!(
                            "{value:#x} does not fit. It has to be a multiple of {:#x}, up to {most:#x}.",
                            1u64 << n
                        ),
                    }
                })?;
                let cut = |number: u128| number.to_le_bytes()[..old.len()].to_vec();
                (cut(raw), cut(bits::mask(pieces)))
            }
        };
        Ok(Self { site: site.clone(), before, after, mask })
    }

    fn show(&self, bytes: &[u8]) -> String {
        joined(self.site.part.show(bytes))
    }
}

impl Hardware {
    /// Prepares a change without making it. Values can be numbers, symbols and sums of them, or what the field calls
    /// them, such as `read-only`.
    pub fn plan(&self, path: &str, value: &str) -> Result<Plan> {
        self.prepare(path, value, &self.atlas(false)?)
    }

    fn prepare(&self, path: &str, value: &str, atlas: &Atlas) -> Result<Plan> {
        let (path, field) = atlas.locate(path)?;
        let site = field.site.as_ref().filter(|_| field.fixed.is_empty());
        let site = site.with_context(|| match field.fixed.as_str() {
            "" => format!("{path} cannot be changed."),
            why => format!("{path} cannot be changed. {why}"),
        })?;
        let number = match &site.part {
            Part::Text => None,
            Part::Bits(_, form) => Some(match form.parse(value) {
                Some(number) => number,
                None => atlas.evaluate(atlas.cpu_of(&path), value).map_err(|e| {
                    let words = field.choices();
                    let hint =
                        if words.is_empty() { String::new() } else { format!(" It can be: {}.", words.join("; ")) };
                    anyhow!("{e:#}{hint}")
                })?,
            }),
        };
        let edit = Edit::of(site, self.fetch(&site.home)?, site.home.length(), value, number)?;
        let was = edit.before.as_deref().map_or(String::new(), |b| edit.show(b));
        let same = edit.before.as_ref().is_some_and(|b| masked(b, &edit.mask).eq(masked(&edit.after, &edit.mask)));
        ensure!(!same, "{path} is {was} already.");
        Ok(Plan { path, was, now: edit.show(&edit.after), risk: field.risk, edit })
    }

    /// Makes changes together: all of them, or none if one fails or is not what it was when it was prepared.
    pub fn apply(&self, plans: &[Plan], why: &str) -> Result<Vec<Change>> {
        self.held(|| self.make_all(plans, why))
    }

    fn make_all(&self, plans: &[Plan], why: &str) -> Result<Vec<Change>> {
        let mut results = Vec::new();
        for (index, plan) in plans.iter().enumerate() {
            match self.make(plan) {
                Ok(now) => results.push(now),
                Err(e) => {
                    let done = &plans[..index];
                    let failed = done.iter().rev().map(|p| self.unmake(&p.edit)).filter(Result::is_err).count();
                    self.settle(done)?;
                    let others = match (done.is_empty(), failed) {
                        (true, _) => "",
                        (_, 0) => " The changes before it were taken back.",
                        _ => " The changes before it could not all be taken back.",
                    };
                    bail!("{e:#}{others}");
                }
            }
        }
        self.settle(plans)?;
        let made = plans.iter().zip(results);
        Ok(made.map(|(p, now)| self.enter(why, p.path.clone(), p.was.clone(), now, Some(p.edit.clone()))).collect())
    }

    /// Prepares and makes changes in one go, without the guest running in between.
    pub fn change(&self, wanted: &[(String, String)], why: &str) -> Result<Vec<Change>> {
        self.held(|| {
            let atlas = self.atlas(false)?;
            let plans =
                wanted.iter().map(|(path, value)| self.prepare(path, value, &atlas)).collect::<Result<Vec<_>>>()?;
            self.make_all(&plans, why)
        })
    }

    /// Writes one change, and says what is there afterwards.
    fn make(&self, plan: &Plan) -> Result<String> {
        let edit = &plan.edit;
        let current = self.fetch(&edit.site.home)?;
        if let (Some(before), Some(current)) = (&edit.before, &current) {
            ensure!(
                masked(before, &edit.mask).eq(masked(current, &edit.mask)),
                "{} is {} now, and not {} any more. Look again before changing it.",
                plan.path,
                edit.show(current),
                plan.was
            );
        }
        // The guest may have changed what is next to it.
        let next = merged(current.as_deref(), &edit.after, &edit.mask);
        self.store(&edit.site.home, &next)?;
        let Some(back) = self.fetch(&edit.site.home)? else { return Ok(plan.now.clone()) };
        if masked(&back, &edit.mask).eq(masked(&edit.after, &edit.mask)) {
            return Ok(plan.now.clone());
        }
        let now = edit.show(&back);
        ensure!(now != plan.was, "The machine does not take {} for {}. It stays {now}.", plan.now, plan.path);
        Ok(format!("{now}, although {} was written", plan.now))
    }

    fn unmake(&self, edit: &Edit) -> Result<()> {
        let before = edit.before.as_deref().context("It is not known what was there.")?;
        let current = self.fetch(&edit.site.home)?;
        self.store(&edit.site.home, &merged(current.as_deref(), before, &edit.mask))
    }

    fn settle(&self, plans: &[Plan]) -> Result<()> {
        if plans.iter().any(|p| p.edit.site.is_mapping) && self.has_debugger() {
            self.forget_translations()?;
        }
        Ok(())
    }

    /// `None` for what is not read, because reading would be an access of its own.
    fn fetch(&self, home: &Home) -> Result<Option<Vec<u8>>> {
        Ok(Some(match home {
            Home::Register { cpu, name, width } => {
                let value = register(self.arch, &self.registers(*cpu)?, name);
                let value = value.with_context(|| format!("QEMU does not show the register {name}."))?;
                value.to_le_bytes()[..*width].to_vec()
            }
            Home::Memory(parts) => {
                let mut bytes = Vec::new();
                for (address, length) in parts {
                    bytes.extend(self.read(Space::Physical, *address, *length, 1)?);
                }
                bytes
            }
            Home::Config { slot, offset, width } => self.read_config(*slot, *offset, *width as usize)?,
            Home::Route(pin) => {
                self.routes()?.1.get(*pin as usize).context("There is no such line.")?.to_le_bytes().into()
            }
            // The three registers of a serial port that are kept here can be read as often as one likes.
            Home::Port { port: 0x3F9 | 0x3FB | 0x3FC, width: 1 } => {
                let Home::Port { port, .. } = home else { unreachable!() };
                vec![self.port_in(*port, 1)? as u8]
            }
            Home::Device { address, width: 4 } if is_quiet(self.arch, *address) => {
                self.read(Space::Physical, *address, 4, 4)?
            }
            Home::Device { .. } | Home::Port { .. } => return Ok(None),
        }))
    }

    fn store(&self, home: &Home, bytes: &[u8]) -> Result<()> {
        match home {
            Home::Register { cpu, name, .. } => self.put_register(*cpu, name, super::wide(bytes) as u64),
            Home::Memory(parts) => {
                let mut rest = bytes;
                for (address, length) in parts {
                    let (part, next) = rest.split_at(*length);
                    self.put(Space::Physical, *address, part, 1)?;
                    rest = next;
                }
                Ok(())
            }
            Home::Device { address, width } => self.put(Space::Physical, *address, bytes, *width),
            Home::Config { slot, offset, width } => self.put_config(*slot, *offset, *width, super::wide(bytes) as u32),
            Home::Port { port, width } => self.put_port(*port, *width, super::wide(bytes) as u64),
            Home::Route(pin) => self.set_route(*pin, super::wide(bytes) as u64),
        }
    }

    /// The entries of the I/O APIC, and which of its registers the guest has chosen, without touching it.
    pub(super) fn routes(&self) -> Result<(u8, Vec<u64>)> {
        let text = self.monitor(None, "info pic")?;
        parse_routes(&text).context("This machine has no I/O APIC.")
    }

    fn set_route(&self, pin: u32, value: u64) -> Result<()> {
        const APIC: u64 = 0xFEC0_0000;
        let (chosen, _) = self.routes()?;
        let word = |at: u64, value: u32| self.put(Space::Physical, APIC + at, &value.to_le_bytes(), 4);
        let result = (|| {
            for (register, half) in [(0x10 + pin * 2, value as u32), (0x11 + pin * 2, (value >> 32) as u32)] {
                word(0, register)?;
                word(0x10, half)?;
            }
            Ok(())
        })();
        // The guest could be in between choosing a register and using it.
        word(0, chosen as u32)?;
        result
    }

    /// Does something that changes `home` to `bytes`, and writes that down if the changes are signed.
    pub(in super::super) fn noted(
        &self,
        home: impl FnOnce() -> Result<Home>,
        bytes: &[u8],
        work: impl FnOnce() -> Result<()>,
    ) -> Result<()> {
        if self.who.is_none() || bytes.is_empty() {
            return work();
        }
        let home = home()?;
        let before = if bytes.len() <= MOST_KEPT { self.fetch(&home)? } else { None };
        work()?;
        let part = Part::Bits(bits::whole((bytes.len().min(8) * 8) as u8), Form::Hex);
        let is_number = !matches!(home, Home::Memory(_));
        let show = |bytes: &[u8]| if is_number { part.show(bytes).0 } else { few(bytes) };
        let (was, now) = (before.as_deref().map_or(String::new(), show), show(bytes));
        let path = home.path();
        let edit = Edit {
            // Whatever is in memory could be a page table.
            site: Site { is_mapping: matches!(home, Home::Memory(_)), home, part },
            before,
            after: if bytes.len() <= MOST_KEPT { bytes.to_vec() } else { Vec::new() },
            mask: if bytes.len() <= MOST_KEPT { vec![0xFF; bytes.len()] } else { Vec::new() },
        };
        self.enter("", path, was, now, Some(edit));
        Ok(())
    }

    fn enter(&self, why: &str, path: String, was: String, now: String, edit: Option<Edit>) -> Change {
        let mut journal = self.session.bench.journal.lock().unwrap();
        let change = Change {
            id: journal.last().map_or(1, |c| c.id + 1),
            when: SystemTime::now(),
            who: self.who.clone().unwrap_or_default(),
            why: why.to_owned(),
            path,
            was,
            now,
            undone_by: None,
            edit,
        };
        journal.push(change.clone());
        if journal.len() > MOST_CHANGES {
            journal.remove(0);
        }
        change
    }

    /// All changes since the machine was powered on, the newest last.
    pub fn changes(&self) -> Vec<Change> {
        self.session.bench.journal.lock().unwrap().clone()
    }

    /// Puts back what was there before a change, unless something else has been written there since.
    pub fn undo(&self, id: u32) -> Result<Change> {
        let change = self.changes().into_iter().find(|c| c.id == id);
        let change = change.with_context(|| format!("There is no change {id}."))?;
        if let Some(by) = change.undone_by {
            bail!("Change {id} was taken back already, by change {by}.");
        }
        let edit = change.edit.filter(|e| e.before.is_some());
        let edit = edit.with_context(|| {
            format!("What {} was before change {id} is not known, so it cannot be taken back.", change.path)
        })?;
        let mut back = edit.clone();
        back.after = edit.before.unwrap();
        back.before = Some(edit.after);
        let plan = Plan { path: change.path, was: change.now, now: change.was, risk: String::new(), edit: back };
        let mut made = self.apply(&[plan], &format!("takes back change {id}"))?;
        let made = made.pop().context("Nothing was changed.")?;
        let mut journal = self.session.bench.journal.lock().unwrap();
        if let Some(change) = journal.iter_mut().find(|c| c.id == id) {
            change.undone_by = Some(made.id);
        }
        Ok(made)
    }

    /// Where bytes of an address space are in the machine's memory.
    pub(in super::super) fn spots(&self, space: Space, address: u64, length: usize) -> Result<Home> {
        let view = self.view()?;
        let mut parts: Vec<(u64, usize)> = Vec::new();
        let mut device = false;
        self.pieces(&view, space, address, length, |region, physical, part| {
            device |= region.kind == super::super::Kind::Device;
            match parts.last_mut() {
                Some((start, length)) if *start + *length as u64 == physical => *length += part.len(),
                _ => parts.push((physical, part.len())),
            }
            Ok(())
        })?;
        let (first, _) = *parts.first().context("There is nothing to change.")?;
        Ok(if device { Home::Device { address: first, width: length.min(8) as u8 } } else { Home::Memory(parts) })
    }
}

/// A register by one of the names that people use for it. QEMU has its own.
pub(super) fn register(arch: Arch, registers: &Registers, name: &str) -> Option<u64> {
    let name = name.to_ascii_lowercase();
    let number = |text: &str| text.parse::<u32>().ok();
    match (arch, name.as_str()) {
        (_, "pc") => Some(registers.position()),
        (Arch::Aarch64, "fp") => registers.get("X29"),
        (Arch::Aarch64, "lr") => registers.get("X30"),
        (Arch::Aarch64, "cpsr" | "flags") => registers.get("PSTATE"),
        (Arch::Aarch64, _) if name.strip_prefix('x').and_then(number).is_some() => {
            registers.get(&format!("X{:02}", number(&name[1..])?))
        }
        (Arch::X86_64, "rflags" | "eflags" | "flags") => registers.get("RFL").or_else(|| registers.get("EFL")),
        // Outside of 64-bit code only the lower half is shown.
        (Arch::X86_64, _) if name.starts_with('r') => {
            registers.get(&name).or_else(|| registers.get(&format!("E{}", &name[1..])))
        }
        _ => registers.get(&name),
    }
}

/// Registers of the serial port on ARM boards that only show and set how it works.
fn is_quiet(arch: Arch, address: u64) -> bool {
    arch == Arch::Aarch64 && matches!(address, 0x900_0018 | 0x900_002C | 0x900_0030 | 0x900_0038)
}

impl Home {
    fn length(&self) -> usize {
        match self {
            Home::Register { width, .. } => *width,
            Home::Memory(parts) => parts.iter().map(|p| p.1).sum(),
            Home::Device { width, .. } | Home::Config { width, .. } | Home::Port { width, .. } => *width as usize,
            Home::Route(_) => 8,
        }
    }

    fn path(&self) -> String {
        match self {
            Home::Register { cpu, name, .. } => match name.to_lowercase().as_str() {
                name if name.starts_with("cr") || name == "efer" => format!("cpu{cpu}/{name}"),
                "eflags" | "rflags" | "rfl" | "pstate" | "cpsr" => format!("cpu{cpu}/flags"),
                name => format!("cpu{cpu}/registers/{name}"),
            },
            Home::Memory(parts) => format!("physical/{:#x}", parts.first().map_or(0, |p| p.0)),
            Home::Device { address, .. } => format!("physical/{address:#x}"),
            Home::Config { slot, offset, .. } => format!("pci/{slot} at {offset:#x}"),
            Home::Port { port, .. } => format!("port {port:#x}"),
            Home::Route(pin) => format!("ioapic/{pin}"),
        }
    }
}

fn merged(current: Option<&[u8]>, wanted: &[u8], mask: &[u8]) -> Vec<u8> {
    let Some(current) = current else { return wanted.to_vec() };
    current.iter().zip(wanted).zip(mask).map(|((c, w), m)| c & !m | w & m).collect()
}

fn parse_routes(text: &str) -> Option<(u8, Vec<u64>)> {
    let start = text.find("ioapic0:")?;
    let number = |text: &str| u64::from_str_radix(text.trim_start_matches("0x"), 16).ok();
    let mut lines = text[start..].lines();
    let chosen = lines.next()?.split("sel=").nth(1)?.split_whitespace().next()?;
    let routes = lines.take_while(|l| l.trim_start().starts_with("pin "));
    let routes: Vec<_> = routes.filter_map(|l| number(l.split_whitespace().nth(2)?)).collect();
    Some((number(chosen)? as u8, routes))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_change_leaves_the_bits_next_to_it_alone() {
        let site =
            Site { home: Home::Route(1), part: Part::Bits(bits::RFLAGS[9].pieces, Form::Number), is_mapping: false };
        let edit = Edit::of(&site, Some(vec![0xFF, 0x0F]), 2, "", Some(2)).unwrap();
        assert_eq!((edit.after.as_slice(), edit.mask.as_slice()), (&[0xFF, 0x2F][..], &[0, 0x30][..]));
        assert_eq!(merged(Some(&[0, 0x40]), &edit.after, &edit.mask), [0, 0x60]);
        let error = Edit::of(&site, Some(vec![0; 2]), 2, "", Some(4)).unwrap_err().to_string();
        assert!(error.contains("The most is 0x3"), "{error}");
    }

    #[test]
    fn text_has_to_fit_and_is_filled_up() {
        let site = Site { home: Home::Route(0), part: Part::Text, is_mapping: false };
        let edit = Edit::of(&site, Some(b"swapper/0".to_vec()), 9, "\"idle\"", None).unwrap();
        assert_eq!(edit.after, b"idle\0\0\0\0\0");
        assert!(Edit::of(&site, Some(vec![0; 2]), 2, "long", None).is_err());
    }

    #[test]
    fn reads_the_interrupt_routes() {
        let text = "pic1: irr=0x00\nioapic0: ver=0x20 id=0x00 sel=0x12 (redir[1])\n  pin 0  0x0000000000010000 dest=0 \
                    vec=0   active-hi\n  pin 1  0x0100000000000931 dest=1 vec=49  active-hi\n  IRR      (none)\n";
        assert_eq!(parse_routes(text), Some((0x12, vec![0x1_0000, 0x0100_0000_0000_0931])));
        assert_eq!(parse_routes("GICv3"), None);
    }
}
