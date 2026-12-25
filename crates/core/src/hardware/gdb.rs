//! The few words of GDB's remote protocol that are needed to stop, step and change emulated processors.

use std::collections::HashMap;
use std::io::{BufRead, BufReader, ErrorKind, Read, Write};
use std::path::Path;
use std::time::Duration;

use anyhow::{Context, Result, bail, ensure};

use crate::net::Stream;

const PATIENCE: Duration = Duration::from_secs(10);

/// Pauses the guest when it connects. The guest stays paused when it goes.
pub struct Debugger(BufReader<Stream>);

/// Why the processors stopped.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Halt {
    pub cpu: u32,
    /// The address a watched access went to.
    pub watched: Option<u64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Trap {
    /// Before the instruction there runs.
    Run,
    Write(u32),
    Read(u32),
    Access(u32),
}

impl Trap {
    fn words(self, address: u64, instruction: u32) -> String {
        let (kind, length) = match self {
            Trap::Run => (0, instruction),
            Trap::Write(length) => (2, length),
            Trap::Read(length) => (3, length),
            Trap::Access(length) => (4, length),
        };
        format!("{kind},{address:x},{length:x}")
    }
}

impl Debugger {
    pub fn connect(socket: &Path) -> Result<Self> {
        let stream = Stream::connect(socket).context("connecting to QEMU's debugger interface")?;
        stream.set_read_timeout(Some(PATIENCE))?;
        let mut debugger = Self(BufReader::new(stream));
        // Otherwise replies name processors in another way.
        debugger.ask("qSupported:multiprocess+;vContSupported+")?;
        Ok(debugger)
    }

    fn send(&mut self, words: &str) -> Result<()> {
        let sum = words.bytes().fold(0u8, u8::wrapping_add);
        Ok(self.0.get_mut().write_all(format!("${words}#{sum:02x}").as_bytes())?)
    }

    /// The next packet, without the acknowledgements between them.
    fn receive(&mut self) -> std::io::Result<String> {
        let mut bytes = Vec::new();
        self.0.read_until(b'$', &mut bytes)?;
        bytes.clear();
        self.0.read_until(b'#', &mut bytes)?;
        let mut sum = [0; 2];
        self.0.read_exact(&mut sum)?;
        self.0.get_mut().write_all(b"+")?;
        bytes.pop();
        Ok(String::from_utf8_lossy(&bytes).into_owned())
    }

    fn ask(&mut self, words: &str) -> Result<String> {
        self.send(words)?;
        self.receive().context("waiting for QEMU's debugger interface")
    }

    fn expect_ok(&mut self, words: &str, what: &str) -> Result<()> {
        let answer = self.ask(words)?;
        ensure!(
            answer == "OK",
            "QEMU could not {what}{}.",
            if answer.is_empty() { ", it does not support that" } else { "" }
        );
        Ok(())
    }

    /// `instruction` is the length of the shortest instruction of the processor.
    pub fn set_trap(&mut self, trap: Trap, address: u64, instruction: u32) -> Result<()> {
        self.expect_ok(&format!("Z{}", trap.words(address, instruction)), "stop the guest at that address")
    }

    pub fn clear_trap(&mut self, trap: Trap, address: u64, instruction: u32) -> Result<()> {
        self.expect_ok(&format!("z{}", trap.words(address, instruction)), "remove a stop")
    }

    pub fn step(&mut self, cpu: u32) -> Result<()> {
        halt(&self.ask(&format!("vCont;s:p01.{:02x}", cpu + 1))?).map(drop)
    }

    /// Like [`Debugger::step`] for a processor that sleeps until an interrupt, which steps usually hold back.
    pub fn wake_and_step(&mut self, cpu: u32) -> Result<()> {
        let usual = self.ask("qqemu.sstep")?;
        self.expect_ok("Qqemu.sstep=1", "let interrupts through")?;
        let result = self.step(cpu);
        self.expect_ok(&format!("Qqemu.sstep={}", usual.trim_start_matches("0x")), "hold interrupts back again")?;
        result
    }

    /// Lets the guest run until a trap or the end of `timeout`.
    pub fn run(&mut self, timeout: Duration) -> Result<Option<Halt>> {
        self.send("vCont;c")?;
        self.0.get_ref().set_read_timeout(Some(timeout.max(Duration::from_millis(1))))?;
        let answer = self.receive();
        self.0.get_ref().set_read_timeout(Some(PATIENCE))?;
        match answer {
            Ok(reply) => halt(&reply).map(Some),
            Err(e) if matches!(e.kind(), ErrorKind::TimedOut | ErrorKind::WouldBlock) => {
                self.0.get_mut().write_all(&[3])?;
                self.receive().context("pausing the guest")?;
                Ok(None)
            }
            Err(e) => Err(e).context("waiting for the guest to stop"),
        }
    }

    /// The numbers of all system registers of an ARM processor.
    pub fn system_registers(&mut self) -> Result<HashMap<String, u32>> {
        // QEMU makes the list when somebody asks what the processor has.
        self.document("target.xml")?;
        let list = self.document("system-registers.xml")?;
        let value =
            |line: &str, name: &str| Some(line.split_once(&format!("{name}=\""))?.1.split_once('"')?.0.to_owned());
        let numbers = list.split("<reg ").filter_map(|r| Some((value(r, "name")?, value(r, "regnum")?.parse().ok()?)));
        Ok(numbers.collect())
    }

    fn document(&mut self, name: &str) -> Result<String> {
        let mut text = String::new();
        loop {
            let part = self.ask(&format!("qXfer:features:read:{name}:{:x},ff0", text.len()))?;
            let (last, more) = (part.strip_prefix('l'), part.strip_prefix('m'));
            text += last.or(more).context("QEMU does not say which registers the processor has.")?;
            if last.is_some() {
                return Ok(text);
            }
        }
    }

    pub fn register(&mut self, cpu: u32, number: u32) -> Result<u64> {
        self.expect_ok(&format!("Hgp01.{:02x}", cpu + 1), "find the processor")?;
        let digits = self.ask(&format!("p{number:x}"))?;
        let value = u64::from_str_radix(&digits, 16).ok().filter(|_| digits.len() == 16);
        value.map(u64::swap_bytes).context("QEMU does not tell the value of that register.")
    }

    pub fn set_register(&mut self, cpu: u32, number: u32, bytes: &[u8]) -> Result<()> {
        self.expect_ok(&format!("Hgp01.{:02x}", cpu + 1), "find the processor")?;
        let digits: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
        self.expect_ok(&format!("P{number:x}={digits}"), "change that register")
    }
}

/// `T05thread:p01.02;watch:ffff800080001000;`
fn halt(reply: &str) -> Result<Halt> {
    let Some(details) = reply.strip_prefix('T') else {
        bail!("Unexpected answer from the debugger interface: {reply}")
    };
    let mut found = Halt { cpu: 0, watched: None };
    for (name, value) in details.get(2..).unwrap_or("").split(';').filter_map(|d| d.split_once(':')) {
        match name {
            "thread" => {
                let number = value.rsplit('.').next().and_then(|n| u32::from_str_radix(n, 16).ok());
                found.cpu = number.unwrap_or(1).saturating_sub(1);
            }
            "watch" | "rwatch" | "awatch" => found.watched = u64::from_str_radix(value, 16).ok(),
            _ => {}
        }
    }
    Ok(found)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn understands_why_the_guest_stopped() {
        assert_eq!(halt("T05thread:p01.03;").unwrap(), Halt { cpu: 2, watched: None });
        let watched = halt("T05thread:p01.01;watch:ffff800080001000;").unwrap();
        assert_eq!(watched, Halt { cpu: 0, watched: Some(0xffff_8000_8000_1000) });
        assert!(halt("E22").is_err());
    }
}
