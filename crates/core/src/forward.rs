//! Forwarding ports of this computer to a guest, also while it runs.

use std::net::{Ipv4Addr, TcpListener, UdpSocket};

use anyhow::{Context, Result, bail, ensure};
use serde_json::json;

use crate::model::{Network, Nic, PortForward};
use crate::qmp::Qmp;
use crate::vm::Vm;

fn rule(forward: &PortForward) -> String {
    let protocol = if forward.udp { "udp" } else { "tcp" };
    let ip = if forward.host_ip.is_empty() { "127.0.0.1" } else { &forward.host_ip };
    format!("{protocol}:{ip}:{}", forward.host_port)
}

/// These commands exist only in the monitor for people, which answers with text when something is wrong.
fn tell(qmp: &Qmp, command: String, success: &str) -> Result<()> {
    let answer = qmp.execute("human-monitor-command", json!({ "command-line": command }))?;
    let answer = answer.as_str().unwrap_or_default().trim();
    ensure!(answer.is_empty() || answer.contains(success), "QEMU could not change the forwarded ports: {answer}");
    Ok(())
}

impl Vm {
    /// Forwards a port on 127.0.0.1 to one of the guest and keeps doing so after restarts. Without `host_port`
    /// any free one is used. Returns the one in use.
    pub fn forward_port(&self, guest_port: u16, host_port: Option<u16>, udp: bool, note: &str) -> Result<u16> {
        let _operation = self.begin("Forwarding a port")?;
        let mut config = self.status().config;
        let nat = |n: &&mut Nic| n.network == Network::Nat;
        let nic = config.nics.iter_mut().find(nat).context(
            "Ports can only be forwarded to a network adapter that uses NAT. With bridged networking, use the \
             guest's own address.",
        )?;
        if let Some(existing) = nic
            .forwards
            .iter()
            .find(|f| f.guest_port == guest_port && f.udp == udp && host_port.is_none_or(|p| p == f.host_port))
        {
            return Ok(existing.host_port);
        }
        if let Some(taken) = host_port.filter(|p| nic.forwards.iter().any(|f| f.host_port == *p && f.udp == udp)) {
            bail!("Port {taken} of this computer is already forwarded to another port of the guest.");
        }
        let host_port = free_port(host_port, udp)?;
        let forward = PortForward { udp, host_ip: String::new(), host_port, guest_port, description: note.to_owned() };
        if let Some(session) = self.session() {
            tell(&session.qmp, format!("hostfwd_add {} {}-:{guest_port}", nic.id, rule(&forward)), "")?;
        }
        nic.forwards.push(forward);
        self.save_config(&config)?;
        Ok(host_port)
    }

    pub fn stop_forwarding(&self, host_port: u16, udp: bool) -> Result<()> {
        let _operation = self.begin("Removing a forwarded port")?;
        let mut config = self.status().config;
        for nic in &mut config.nics {
            let Some(at) = nic.forwards.iter().position(|f| f.host_port == host_port && f.udp == udp) else { continue };
            let forward = nic.forwards.remove(at);
            if let Some(session) = self.session() {
                tell(&session.qmp, format!("hostfwd_remove {} {}", nic.id, rule(&forward)), "removed")?;
            }
            return self.save_config(&config);
        }
        bail!("Port {host_port} is not forwarded.")
    }
}

fn free_port(wanted: Option<u16>, udp: bool) -> Result<u16> {
    let port = wanted.unwrap_or(0);
    let address = (Ipv4Addr::LOCALHOST, port);
    let bound = if udp {
        UdpSocket::bind(address).and_then(|s| s.local_addr())
    } else {
        TcpListener::bind(address).and_then(|s| s.local_addr())
    };
    Ok(bound.with_context(|| format!("Port {port} of this computer is in use"))?.port())
}
