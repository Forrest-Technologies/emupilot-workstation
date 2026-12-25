//! QEMU's test channel: reads and writes the bus as a device or processor would, next to the running guest.

use std::io::{BufRead, BufReader, Write};
use std::path::Path;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use serde_json::json;

use crate::base64;
use crate::net::Stream;
use crate::qmp::Qmp;

const NAME: &str = "probe";
/// How much is written with one command.
const PIECE: usize = 48 << 10;

pub struct Probe(BufReader<Stream>);

impl Probe {
    /// The channel stays once it was opened, so a restarted app finds it again.
    pub fn open(qmp: &Qmp, socket: &Path) -> Result<Self> {
        let stream = match Stream::connect(socket) {
            Ok(stream) => stream,
            Err(_) => {
                let path = socket.to_string_lossy().replace('\\', "/");
                let backend = json!({
                    "type": "socket",
                    "data": { "addr": { "type": "unix", "data": { "path": path } }, "server": true, "wait": false },
                });
                qmp.execute("chardev-add", json!({ "id": NAME, "backend": backend }))?;
                // Without this QEMU writes every command to its error output.
                let object = json!({ "qom-type": "qtest", "id": NAME, "chardev": NAME, "log": "none" });
                qmp.execute("object-add", object)?;
                Stream::connect(socket).context("connecting to QEMU's test channel")?
            }
        };
        stream.set_read_timeout(Some(Duration::from_secs(10)))?;
        Ok(Self(BufReader::new(stream)))
    }

    fn ask(&mut self, command: &str) -> Result<String> {
        self.0.get_mut().write_all(format!("{command}\n").as_bytes())?;
        loop {
            let mut line = String::new();
            if self.0.read_line(&mut line).context("waiting for QEMU's test channel")? == 0 {
                bail!("QEMU closed its test channel.");
            }
            let (word, rest) = line.trim_end().split_once(' ').unwrap_or((line.trim_end(), ""));
            match word {
                "OK" => return Ok(rest.to_owned()),
                "IRQ" => {}
                _ => bail!("QEMU refused to access the bus: {}", rest.trim()),
            }
        }
    }

    fn number(&mut self, command: &str) -> Result<u64> {
        let answer = self.ask(command)?;
        let digits = answer.trim().trim_start_matches("0x");
        u64::from_str_radix(digits, 16).with_context(|| format!("unexpected answer from the bus: '{answer}'"))
    }

    /// One access of 1, 2, 4 or 8 bytes. Devices tell these apart.
    pub fn read(&mut self, address: u64, width: u8) -> Result<u64> {
        self.number(&format!("read{} {address:#x}", letter(width)?))
    }

    pub fn write(&mut self, address: u64, width: u8, value: u64) -> Result<()> {
        self.ask(&format!("write{} {address:#x} {value:#x}", letter(width)?)).map(drop)
    }

    /// Memory rather than registers. Translated code there is thrown away.
    pub fn write_memory(&mut self, address: u64, bytes: &[u8]) -> Result<()> {
        for (piece, at) in bytes.chunks(PIECE).zip((address..).step_by(PIECE)) {
            self.ask(&format!("b64write {at:#x} {:#x} {}", piece.len(), base64::encode(piece)))?;
        }
        Ok(())
    }

    /// Memory as the bus has it, for where this program cannot look into QEMU itself.
    pub fn read_memory(&mut self, address: u64, bytes: &mut [u8]) -> Result<()> {
        for (piece, at) in bytes.chunks_mut(PIECE).zip((address..).step_by(PIECE)) {
            let answer = self.ask(&format!("b64read {at:#x} {:#x}", piece.len()))?;
            let read = base64::decode(answer.trim()).filter(|r| r.len() == piece.len());
            piece.copy_from_slice(&read.context("QEMU's test channel answered with something else than memory.")?);
        }
        Ok(())
    }

    pub fn port_in(&mut self, port: u16, width: u8) -> Result<u64> {
        self.number(&format!("in{} {port:#x}", port_letter(width)?))
    }

    pub fn port_out(&mut self, port: u16, width: u8, value: u64) -> Result<()> {
        self.ask(&format!("out{} {port:#x} {value:#x}", port_letter(width)?)).map(drop)
    }

    /// QEMU aborts for lines that do not exist, so the caller has to know that it does.
    pub fn set_line(&mut self, device: &str, line: u32, high: bool) -> Result<()> {
        self.ask(&format!("set_irq_in {device} unnamed-gpio-in {line} {}", high as u8)).map(drop)
    }
}

fn letter(width: u8) -> Result<char> {
    Ok(match width {
        1 => 'b',
        2 => 'w',
        4 => 'l',
        8 => 'q',
        _ => bail!("Devices are accessed 1, 2, 4 or 8 bytes at a time."),
    })
}

fn port_letter(width: u8) -> Result<char> {
    match width {
        8 => bail!("Ports are accessed 1, 2 or 4 bytes at a time."),
        _ => letter(width),
    }
}
