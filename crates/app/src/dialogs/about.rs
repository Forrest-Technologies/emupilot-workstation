//! About, keyboard shortcuts, SSH and renaming.

use std::sync::Arc;

use emupilot_core::model::validate_name;
use emupilot_core::update;
use emupilot_core::vm::Vm;
use windows::Win32::Foundation::HWND;

use super::prompt;
use crate::APP_NAME;
use crate::app::App;
use crate::form::{Event, Form, OK, run};
use crate::icons::Icon;
use crate::shell::size_text;
use crate::win::*;

pub fn show(app: &App) {
    let qemu = app.env.qemu().map_or_else(|_| "not installed".into(), |q| q.version_text());
    let host = &app.env.host;
    let text = format!(
        "Version {}{}\n\nQEMU: {qemu}\nHardware acceleration: {}\nProcessors: {}\nMemory: {}",
        update::VERSION,
        if update::IS_RELEASE { "" } else { ", not from a release" },
        if host.whpx { "available" } else { "turned off in Windows Features" },
        host.cpus,
        size_text(host.memory_mib << 20)
    );
    let mut form = Form::new(&format!("About {APP_NAME}"), 250, 138);
    form.icon(20, Icon::App, 12, 12, 32)
        .label(APP_NAME, 56, 12, 180, 10)
        .text(10, "", 56, 24, 186, 66)
        .link(11, "Virtual machines run on <a>QEMU</a>, free software under the GNU GPL.", 56, 94, 186, 20)
        .button(OK, "OK", 193, 118, 50);
    run(app.hwnd.get(), &form, &mut |d, e| {
        match e {
            Event::Init => {
                d.set_text(10, &text);
                d.focus(OK);
                return true;
            }
            Event::Click(11) => shell_open(d.hwnd, "https://www.qemu.org/"),
            _ => {}
        }
        false
    });
}

pub fn shortcuts(owner: HWND) {
    let groups = [
        (
            "Anywhere",
            "Ctrl+Alt|Return the keyboard and pointer to this computer\n\
             Ctrl+Alt+Enter|Enter or leave full screen\n\
             Ctrl+Alt+Insert|Send Ctrl+Alt+Del to the guest\n\
             Ctrl+Alt+Left, Right|Show the previous or next tab\n\
             Ctrl+Alt+Print Screen|Capture the guest's screen",
        ),
        (
            "While the guest does not have the keyboard",
            "Ctrl+G|Send keyboard and pointer to the guest\n\
             Ctrl+N, Ctrl+O|New or open virtual machine\n\
             Ctrl+B|Power on\n\
             Ctrl+Shift+P|Pause or continue\n\
             Ctrl+D|Virtual machine settings\n\
             Ctrl+M|Snapshot manager\n\
             Ctrl+I|Inspect the hardware\n\
             Ctrl+Tab, Ctrl+W|Next tab, close tab\n\
             F9|Show or hide the library\n\
             F2|Rename in the library",
        ),
    ];
    let height = groups.iter().map(|g| 18 + 11 * g.1.lines().count() as i16).sum::<i16>() + 26;
    let mut form = Form::new("Keyboard Shortcuts", 290, height);
    let mut y = 8;
    for (title, lines) in groups {
        form.group(title, 6, y, 278, 14 + 11 * lines.lines().count() as i16);
        y += 11;
        for line in lines.lines() {
            let (keys, meaning) = line.split_once('|').unwrap_or((line, ""));
            form.label(keys, 14, y, 90, 9).label(meaning, 106, y, 172, 9);
            y += 11;
        }
        y += 7;
    }
    form.button(OK, "Close", 233, height - 20, 50);
    run(owner, &form, &mut |_, _| false);
}

pub fn rename(app: &App, vm: &Arc<Vm>) {
    if let Some(name) = prompt(app.hwnd.get(), "Rename Virtual Machine", "&Name:", &vm.name(), validate_name) {
        app.task(vm, "The virtual machine could not be renamed", move |vm| vm.edit(false, |c| c.name = name));
    }
}

/// Opens a terminal with the SSH client that comes with Windows.
pub fn ssh(app: &App, vm: &Arc<Vm>) {
    let addresses = vm.status().guest.addresses;
    let mut form = Form::new("Connect with SSH", 220, 98);
    form.label("&User name in the guest:", 8, 8, 200, 9)
        .edit(10, 8, 18, 204)
        .label("&Address:", 8, 38, 140, 9)
        .combo_edit(11, 8, 48, 140)
        .label("&Port:", 156, 38, 50, 9)
        .number(12, 156, 48, 56)
        .ok_cancel("Connect");
    let mut target = None;
    run(app.hwnd.get(), &form, &mut |d, e| match e {
        Event::Init => {
            d.fill_combo(11, &addresses, Some(0));
            d.set_text(12, "22");
            d.focus(10);
            true
        }
        Event::Click(OK) => {
            let (user, address) = (d.text(10).trim().to_owned(), d.text(11).trim().to_owned());
            // These end up on a command line, so only what such names can consist of is let through.
            let plain = |s: &str, extra: &str| {
                !s.is_empty() && !s.starts_with('-') && s.chars().all(|c| c.is_alphanumeric() || extra.contains(c))
            };
            let port = d.number(12).filter(|p| (1..=65535).contains(p));
            if !plain(&user, "._-") {
                d.complain(10, "Enter the name of a user in the guest.");
            } else if !plain(&address, ".:-") {
                d.complain(11, "Enter an address or a host name.");
            } else if let Some(port) = port {
                target = Some((user, address, port));
                return false;
            } else {
                d.complain(12, "Enter a port between 1 and 65535.");
            }
            true
        }
        _ => false,
    });
    if let Some((user, address, port)) = target {
        use std::os::windows::process::CommandExt;
        const CREATE_NEW_CONSOLE: u32 = 0x10;
        let started = std::process::Command::new("ssh.exe")
            .args(["-p", &port.to_string(), "-l", &user, "--", &address])
            .creation_flags(CREATE_NEW_CONSOLE)
            .spawn();
        if let Err(e) = started {
            let detail = format!("The OpenSSH client that comes with Windows is needed for this.\n\n{e}");
            show_error(app.hwnd.get(), "SSH could not be started", &detail);
        }
    }
}
