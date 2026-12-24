//! The Virtual Network Editor.

use anyhow::bail;
use emupilot_core::model::Network;
use emupilot_core::prefs::{Networks, Subnet};

use super::prompt;
use crate::app::App;
use crate::form::{Dlg, Event, Form, Id, OK, run};
use crate::icons::Icon;
use crate::win::*;

const NAT_BASE: Id = 10;
const NAT_FIRST: Id = 11;
const HOST_BASE: Id = 12;
const HOST_FIRST: Id = 13;
const SEGMENTS: Id = 14;
const ADD: Id = 15;
const RENAME: Id = 16;
const REMOVE: Id = 17;
const DEFAULTS: Id = 18;

pub fn show(app: &App) {
    let mut networks = app.prefs(|p| p.networks.clone());
    let mut renamed: Vec<(String, String)> = Vec::new();

    let mut form = Form::new("Virtual Network Editor", 300, 250);
    let mut subnet = |y: i16, title: &str, detail: &str, base: Id, first: Id| {
        form.group(title, 8, y, 284, 52)
            .label(detail, 16, y + 11, 268, 9)
            .label("Subnet address:", 16, y + 26, 60, 9)
            .edit(base, 78, y + 24, 70)
            .label("mask 255.255.255.0", 152, y + 26, 66, 9)
            .label("DHCP from:", 219, y + 26, 38, 9)
            .number(first, 258, y + 24, 26)
            .label("The first three addresses belong to this computer and its services.", 16, y + 40, 268, 9);
    };
    subnet(6, "NAT", "Guests share the network connection of this computer.", NAT_BASE, NAT_FIRST);
    subnet(
        64,
        "Host-only",
        "Guests can reach this computer and each other, but nothing beyond.",
        HOST_BASE,
        HOST_FIRST,
    );
    form.group("LAN segments", 8, 122, 284, 84)
        .label("Private networks between guests, without this computer.", 16, 133, 268, 9)
        .list(SEGMENTS, 16, 145, 206, 54)
        .button(ADD, "&Add...", 228, 145, 56)
        .button(RENAME, "Re&name...", 228, 162, 56)
        .button(REMOVE, "&Remove", 228, 179, 56)
        .label("Changes take effect the next time a virtual machine is powered on.", 8, 214, 284, 9)
        .button(DEFAULTS, "Restore &Defaults", 8, 230, 72)
        .ok_cancel("OK");

    let code = run(app.hwnd.get(), &form, &mut |d, e| {
        match e {
            Event::Init => {
                d.set_columns(SEGMENTS, &[("Name", 110), ("Used by", 90)]);
                fill_subnets(d, &networks);
                fill_segments(d, app, &networks, &renamed);
                d.focus(NAT_BASE);
                return true;
            }
            Event::Change(SEGMENTS) => sync_buttons(d),
            Event::Click(DEFAULTS) => {
                let defaults = Networks::default();
                networks.nat = defaults.nat;
                networks.host_only = defaults.host_only;
                fill_subnets(d, &networks);
            }
            Event::Click(ADD) => {
                let suggestion = (1..).map(|n| format!("LAN Segment {n}")).find(|n| !networks.segments.contains(n));
                let check = |name: &str| check_segment(name, &networks.segments);
                if let Some(name) = prompt(d.hwnd, "Add LAN Segment", "&Name:", &suggestion.unwrap(), check) {
                    networks.segments.push(name);
                    fill_segments(d, app, &networks, &renamed);
                    d.select(SEGMENTS, networks.segments.len() - 1);
                    sync_buttons(d);
                }
            }
            Event::Click(RENAME) | Event::Open(SEGMENTS) => {
                let Some(index) = d.selected(SEGMENTS) else { return true };
                let old = networks.segments[index].clone();
                let check = |name: &str| if name == old { Ok(()) } else { check_segment(name, &networks.segments) };
                let new = prompt(d.hwnd, "Rename LAN Segment", "&Name:", &old, check);
                if let Some(new) = new.filter(|n| *n != old) {
                    networks.segments[index] = new.clone();
                    renamed.push((old, new));
                    fill_segments(d, app, &networks, &renamed);
                    sync_buttons(d);
                }
            }
            Event::Click(REMOVE) => {
                let Some(index) = d.selected(SEGMENTS) else { return true };
                let users = users(app, &networks.segments[index], &renamed);
                if !users.is_empty() {
                    let detail =
                        format!("Choose another network for these virtual machines first:\n\n{}", users.join("\n"));
                    show_error(d.hwnd, "This LAN segment is in use", &detail);
                    return true;
                }
                networks.segments.remove(index);
                fill_segments(d, app, &networks, &renamed);
                sync_buttons(d);
            }
            Event::Click(OK) => {
                let nat = Subnet::parse(&d.text(NAT_BASE), &d.text(NAT_FIRST));
                let host_only = Subnet::parse(&d.text(HOST_BASE), &d.text(HOST_FIRST));
                match (nat, host_only) {
                    (Err(e), _) => d.complain(NAT_BASE, &e.to_string()),
                    (_, Err(e)) => d.complain(HOST_BASE, &e.to_string()),
                    (Ok(a), Ok(b)) if a.base == b.base => {
                        d.complain(HOST_BASE, "NAT and host-only need different subnet addresses.");
                    }
                    (Ok(nat), Ok(host_only)) => {
                        (networks.nat, networks.host_only) = (nat, host_only);
                        return false;
                    }
                }
            }
            _ => return false,
        }
        true
    });
    if code != 1 {
        return;
    }
    app.change_prefs(|p| p.networks = networks);
    if !renamed.is_empty() {
        for vm in app.vms.borrow().iter() {
            let renamed = renamed.clone();
            app.task(vm, "A LAN segment could not be renamed", move |vm| {
                let current = |name: &String| current_name(name, &renamed);
                let affected = vm.status().config.nics.iter().any(|n| match &n.network {
                    Network::LanSegment(name) => current(name) != *name,
                    _ => false,
                });
                if !affected {
                    return Ok(());
                }
                // The new name only matters at the next power on, so a running VM can take it too.
                vm.edit(false, |c| {
                    for nic in &mut c.nics {
                        if let Network::LanSegment(name) = &mut nic.network {
                            *name = current(name);
                        }
                    }
                })
            });
        }
    }
}

fn fill_subnets(d: &Dlg, networks: &Networks) {
    for (base, first, subnet) in [(NAT_BASE, NAT_FIRST, &networks.nat), (HOST_BASE, HOST_FIRST, &networks.host_only)] {
        d.set_text(base, &subnet.base.to_string());
        d.set_text(first, &subnet.dhcp_first.to_string());
    }
}

fn fill_segments(d: &Dlg, app: &App, networks: &Networks, renamed: &[(String, String)]) {
    let row = |name: &String| (Some(Icon::Network), vec![name.clone(), users(app, name, renamed).join(", ")]);
    d.fill_list(SEGMENTS, &networks.segments.iter().map(row).collect::<Vec<_>>());
    sync_buttons(d);
}

fn sync_buttons(d: &Dlg) {
    let chosen = d.selected(SEGMENTS).is_some();
    d.enable(RENAME, chosen);
    d.enable(REMOVE, chosen);
}

/// What a segment is called after the renames made in this dialog.
fn current_name(name: &str, renamed: &[(String, String)]) -> String {
    renamed.iter().fold(name.to_owned(), |name, (old, new)| if name == *old { new.clone() } else { name })
}

fn users(app: &App, segment: &str, renamed: &[(String, String)]) -> Vec<String> {
    let uses = |network: &Network| matches!(network, Network::LanSegment(n) if current_name(n, renamed) == segment);
    let vms = app.vms.borrow();
    vms.iter()
        .map(|vm| vm.status().config)
        .filter(|c| c.nics.iter().any(|n| uses(&n.network)))
        .map(|c| c.name)
        .collect()
}

pub fn check_segment(name: &str, existing: &[String]) -> anyhow::Result<()> {
    if name.is_empty() || name.chars().count() > 60 {
        bail!("Enter a name with up to 60 characters.");
    }
    if existing.iter().any(|e| e.eq_ignore_ascii_case(name)) {
        bail!("There is already a LAN segment with this name.");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn renames_are_followed_in_order() {
        let pairs =
            |list: &[(&str, &str)]| list.iter().map(|(a, b)| (a.to_string(), b.to_string())).collect::<Vec<_>>();
        assert_eq!(current_name("a", &pairs(&[("a", "b"), ("b", "c")])), "c");
        assert_eq!(current_name("x", &pairs(&[("a", "b")])), "x");
        // Swapping two names through a third keeps them apart.
        let swap = pairs(&[("a", "t"), ("b", "a"), ("t", "b")]);
        assert_eq!((current_name("a", &swap), current_name("b", &swap)), ("b".into(), "a".into()));
    }
}
