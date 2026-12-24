//! One line for each packet of a recording, so that nobody needs another program for a first look.

use std::net::{Ipv4Addr, Ipv6Addr};

use anyhow::{Result, ensure};

/// Describes the packets in a file as Wireshark uses them: up to `limit` of those whose line contains `filter`.
pub fn describe(file: &[u8], filter: &str, limit: usize) -> Result<Vec<String>> {
    let number = |at: usize| Some(u32::from_le_bytes(file.get(at..at + 4)?.try_into().unwrap()));
    ensure!(number(0) == Some(0xA1B2_C3D4) && number(20) == Some(1), "This is not a recording of an Ethernet adapter.");
    let filter = filter.to_lowercase();
    let mut lines = Vec::new();
    let (mut at, mut start) = (24, None);
    while let (Some(seconds), Some(micros), Some(length)) = (number(at), number(at + 4), number(at + 8)) {
        let Some(packet) = file.get(at + 16..at + 16 + length as usize) else { break };
        let time = seconds as f64 + micros as f64 / 1e6;
        let start = *start.get_or_insert(time);
        let line = format!("{:10.6}  {}", time - start, frame(packet).unwrap_or_else(|| "damaged packet".into()));
        if line.to_lowercase().contains(&filter) {
            lines.push(line);
            if lines.len() == limit {
                break;
            }
        }
        at += 16 + length as usize;
    }
    Ok(lines)
}

fn be16(bytes: &[u8], at: usize) -> Option<u16> {
    Some(u16::from_be_bytes(bytes.get(at..at + 2)?.try_into().unwrap()))
}

fn mac(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect::<Vec<_>>().join(":")
}

fn v4(bytes: &[u8]) -> Option<Ipv4Addr> {
    Some(Ipv4Addr::from(<[u8; 4]>::try_from(bytes.get(..4)?).unwrap()))
}

fn v6(bytes: &[u8]) -> Option<String> {
    Some(format!("[{}]", Ipv6Addr::from(<[u8; 16]>::try_from(bytes.get(..16)?).unwrap())))
}

fn frame(packet: &[u8]) -> Option<String> {
    let kind = be16(packet, 12)?;
    let body = packet.get(14..)?;
    match kind {
        0x0800 => {
            let header = (*body.first()? & 15) as usize * 4;
            let total = (be16(body, 2)? as usize).min(body.len());
            let (from, to) = (v4(&body[12..])?.to_string(), v4(&body[16..])?.to_string());
            // Later fragments have no header of their own.
            if be16(body, 6)? & 0x1FFF != 0 {
                return Some(format!("{from} > {to} IP fragment, {} bytes", total - header));
            }
            transport(body[9], &from, &to, body.get(header..total)?)
        }
        0x86DD => {
            let (from, to) = (v6(&body[8..])?, v6(&body[24..])?);
            transport(*body.get(6)?, &from, &to, &body[40..])
        }
        0x0806 => {
            let (sender, target) = (v4(&body[14..])?, v4(&body[24..])?);
            Some(match be16(body, 6)? {
                1 => format!("ARP who has {target}? Tell {sender}"),
                _ => format!("ARP {sender} is at {}", mac(&body[8..14])),
            })
        }
        _ => Some(format!("{} > {} type {kind:#06x}, {} bytes", mac(&packet[6..12]), mac(&packet[..6]), body.len())),
    }
}

fn transport(protocol: u8, from: &str, to: &str, body: &[u8]) -> Option<String> {
    let ports = || Some((be16(body, 0)?, be16(body, 2)?));
    Some(match protocol {
        6 => {
            let (source, target) = ports()?;
            let flags = *body.get(13)?;
            let names = [(2, "SYN"), (16, "ACK"), (8, "PSH"), (1, "FIN"), (4, "RST"), (32, "URG")];
            let flags: Vec<_> = names.iter().filter(|(bit, _)| flags & bit != 0).map(|(_, name)| *name).collect();
            let data = body.get((body[12] >> 4) as usize * 4..)?;
            let mut line = format!("{from}:{source} > {to}:{target} TCP {}, {} bytes", flags.join("+"), data.len());
            if let Some(name) = server_name(data) {
                line += &format!(", TLS to {name}");
            } else if let Some(request) = http_request(data) {
                line += &format!(", {request}");
            }
            line
        }
        17 => {
            let (source, target) = ports()?;
            let data = body.get(8..)?;
            let mut line = format!("{from}:{source} > {to}:{target} UDP {} bytes", data.len());
            if (source == 53 || target == 53)
                && let Some(name) = question(data)
            {
                line += &format!(", DNS {} {name}", if source == 53 { "answer for" } else { "asks for" });
            }
            line
        }
        1 | 58 => {
            let what = match (protocol, *body.first()?) {
                (1, 8) | (58, 128) => "echo request".into(),
                (1, 0) | (58, 129) => "echo reply".into(),
                (1, 3) | (58, 1) => "destination unreachable".into(),
                (58, 133) => "router solicitation".into(),
                (58, 134) => "router advertisement".into(),
                (58, 135) => "neighbor solicitation".into(),
                (58, 136) => "neighbor advertisement".into(),
                (_, other) => format!("type {other}"),
            };
            format!("{from} > {to} ICMP {what}")
        }
        _ => format!("{from} > {to} protocol {protocol}, {} bytes", body.len()),
    })
}

/// The first name in a DNS message.
fn question(message: &[u8]) -> Option<String> {
    let (mut at, mut name) = (12, String::new());
    loop {
        let length = *message.get(at)? as usize;
        if length == 0 || length > 63 {
            return (!name.is_empty()).then_some(name);
        }
        if !name.is_empty() {
            name.push('.');
        }
        name += &String::from_utf8_lossy(message.get(at + 1..at + 1 + length)?);
        at += 1 + length;
    }
}

fn http_request(data: &[u8]) -> Option<String> {
    let line = data.split(|b| *b == b'\r').next()?;
    let line = std::str::from_utf8(line.get(..line.len().min(200))?).ok()?;
    (line.contains(" HTTP/1.") || line.starts_with("HTTP/1.")).then(|| line.to_owned())
}

/// Who a TLS connection is for, from the first message of the client.
fn server_name(data: &[u8]) -> Option<String> {
    if data.first()? != &22 || data.get(5)? != &1 {
        return None;
    }
    let mut at = 5 + 4 + 2 + 32;
    at += 1 + *data.get(at)? as usize;
    at += 2 + be16(data, at)? as usize;
    at += 1 + *data.get(at)? as usize;
    at += 2;
    loop {
        let (kind, length) = (be16(data, at)?, be16(data, at + 2)? as usize);
        if kind == 0 {
            let name = data.get(at + 9..at + 4 + length)?;
            return Some(String::from_utf8_lossy(name).into_owned());
        }
        at += 4 + length;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn recording(packets: &[Vec<u8>]) -> Vec<u8> {
        let mut file = Vec::new();
        for number in [0xA1B2_C3D4u32, 0x0004_0002, 0, 0, 65535, 1] {
            file.extend(number.to_le_bytes());
        }
        for (i, packet) in packets.iter().enumerate() {
            for number in [100 + i as u32, 500_000, packet.len() as u32, packet.len() as u32] {
                file.extend(number.to_le_bytes());
            }
            file.extend(packet);
        }
        file
    }

    fn ipv4(protocol: u8, body: &[u8]) -> Vec<u8> {
        let mut packet = vec![0; 12];
        packet.extend([8, 0, 0x45, 0]);
        packet.extend((20 + body.len() as u16).to_be_bytes());
        packet.extend([0, 0, 0, 0, 64, protocol, 0, 0, 10, 0, 2, 15, 10, 0, 2, 3]);
        packet.extend(body);
        packet
    }

    #[test]
    fn describes_common_packets() {
        let mut tcp = vec![0xC0, 0, 0, 80, 0, 0, 0, 0, 0, 0, 0, 0, 0x50, 0x18, 0, 0, 0, 0, 0, 0];
        tcp.extend(b"GET / HTTP/1.1\r\nHost: x\r\n");
        let mut dns = vec![0xC0, 1, 0, 53, 0, 0, 0, 0, 0, 1, 1, 0, 0, 1, 0, 0, 0, 0, 0, 0];
        dns.extend(b"\x07example\x03com\x00\x00\x01\x00\x01");
        let mut arp = vec![0xFF; 12];
        arp.extend([8, 6, 0, 1, 8, 0, 6, 4, 0, 1, 1, 2, 3, 4, 5, 6, 10, 0, 2, 15, 0, 0, 0, 0, 0, 0, 10, 0, 2, 2]);
        let file = recording(&[ipv4(6, &tcp), ipv4(17, &dns), arp, vec![1, 2, 3]]);
        let lines = describe(&file, "", 100).unwrap();
        assert_eq!(lines[0], "  0.000000  10.0.2.15:49152 > 10.0.2.3:80 TCP ACK+PSH, 25 bytes, GET / HTTP/1.1");
        assert_eq!(lines[1], "  1.000000  10.0.2.15:49153 > 10.0.2.3:53 UDP 29 bytes, DNS asks for example.com");
        assert_eq!(lines[2], "  2.000000  ARP who has 10.0.2.2? Tell 10.0.2.15");
        assert!(lines[3].ends_with("damaged packet"));
        assert_eq!(describe(&file, "dns", 100).unwrap().len(), 1);
        assert!(describe(b"something else that is long enough", "", 1).is_err());
    }

    #[test]
    fn finds_the_name_in_a_tls_hello() {
        let mut hello = vec![22, 3, 1, 0, 0, 1, 0, 0, 0, 3, 3];
        hello.extend([0; 32]);
        hello.extend([0, 0, 2, 0x13, 1, 1, 0]);
        hello.extend([0, 0]);
        hello.extend([0, 43, 0, 2, 3, 4]);
        hello.extend([0, 0, 0, 16, 0, 14, 0, 0, 11]);
        hello.extend(b"example.com");
        assert_eq!(server_name(&hello).unwrap(), "example.com");
        assert_eq!(server_name(b"\x16\x03"), None);
    }
}
