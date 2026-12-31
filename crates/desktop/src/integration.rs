use super::*;
use emupilot_core::{
    catalog::{self, Family},
    model::SharedFolder,
    setup::{self, Software},
    vm::Status,
};
use std::net::IpAddr;

#[derive(Default)]
pub(super) struct Integration {
    host_port: u16,
    guest_port: u16,
    udp: bool,
}

impl Desktop {
    pub(super) fn integration_settings(&mut self, ui: &mut Ui, status: &Status) {
        self.shared_folders(ui, status);
        self.port_forwarding(ui, status);
    }

    fn shared_folders(&mut self, ui: &mut Ui, status: &Status) {
        ui.collapsing("Shared folders", |ui| {
            let previous = &status.config.options.shared_folders;
            let mut shares = previous.clone();
            ui.checkbox(&mut shares.enabled, "Enable shared folders");
            ui.checkbox(&mut shares.map_drive, "Map a drive in Windows guests");
            ui.small("The guest needs EmuPilot Tools. Share only folders the guest may access.");
            let mut remove = None;
            for (i, share) in shares.folders.iter_mut().enumerate() {
                ui.push_id((status.config.id, i), |ui| {
                    ui.horizontal_wrapped(|ui| {
                        let id = ui.make_persistent_id(("share-name", &share.name));
                        let mut name =
                            ui.data_mut(|data| data.get_temp::<String>(id)).unwrap_or_else(|| share.name.clone());
                        let response = ui.add(TextEdit::singleline(&mut name).id(id).desired_width(125.));
                        if response.changed() {
                            ui.data_mut(|data| data.insert_temp(id, name.clone()));
                        }
                        if name != share.name && ui.button("Rename").clicked() {
                            if emupilot_tools_proto::is_plain_name(&name) {
                                ui.data_mut(|data| {
                                    data.remove_temp::<String>(id);
                                });
                                share.name = name;
                            } else {
                                self.report_error("Enter a valid shared folder name.");
                            }
                        }
                        if ui.button("Choose folder").clicked()
                            && let Some(path) = FileDialog::new().pick_folder()
                        {
                            if let Some(path) = path.to_str() {
                                share.path = path.to_owned();
                            } else {
                                self.report_error("Choose a folder with a valid UTF-8 path.");
                            }
                        }
                        ui.checkbox(&mut share.enabled, "Enabled");
                        ui.checkbox(&mut share.read_only, "Read-only");
                        if ui.button("Remove").clicked() {
                            remove = Some(i);
                        }
                    });
                    ui.small(&share.path);
                });
            }
            if let Some(i) = remove {
                shares.folders.remove(i);
            }
            if ui.button("Add folder").clicked()
                && let Some(path) = FileDialog::new().pick_folder()
            {
                if let Some(path) = path.to_str() {
                    let name = (1..)
                        .map(|i| format!("Share {i}"))
                        .find(|name| !shares.folders.iter().any(|share| &share.name == name))
                        .unwrap();
                    shares.folders.push(SharedFolder { name, path: path.into(), read_only: true, enabled: false });
                } else {
                    self.report_error("Choose a folder with a valid UTF-8 path.");
                }
            }
            if shares != *previous {
                if shares.folders.iter().enumerate().any(|(i, share)| {
                    shares.folders[..i].iter().any(|other| other.name.eq_ignore_ascii_case(&share.name))
                }) {
                    self.report_error("Give each shared folder a different name.");
                } else {
                    self.action(move |vm| {
                        vm.edit(false, |config| config.options.shared_folders = shares)?;
                        announce_shared_folders(&vm).context("Shared folders saved. Could not update EmuPilot Tools.")
                    });
                }
            }
        });
    }

    fn port_forwarding(&mut self, ui: &mut Ui, status: &Status) {
        ui.collapsing("Port forwarding", |ui| {
            let Some(nat) = status.config.nics.iter().find(|nic| nic.network == Network::Nat) else {
                ui.label("Port forwarding requires a NAT network adapter.");
                return;
            };
            let editable = status.power.is_editable();
            ui.add_enabled_ui(editable, |ui| {
                for rule in &nat.forwards {
                    ui.horizontal_wrapped(|ui| {
                        let protocol = if rule.udp { "UDP" } else { "TCP" };
                        let host = if rule.host_ip.is_empty() { "127.0.0.1" } else { &rule.host_ip };
                        ui.label(format!("{protocol} {host}:{} → guest port {}", rule.host_port, rule.guest_port));
                        if ui.button("Remove").clicked() {
                            let id = nat.id.clone();
                            let rule = rule.clone();
                            self.action(move |vm| {
                                vm.edit(true, |config| {
                                    if let Some(nic) = config.nics.iter_mut().find(|nic| nic.id == id) {
                                        nic.forwards.retain(|forward| forward != &rule);
                                    }
                                })
                            });
                        }
                    });
                }
                ui.horizontal_wrapped(|ui| {
                    ui.label("Host port");
                    ui.add(DragValue::new(&mut self.integration.host_port).range(0..=65535));
                    ui.label("Guest port");
                    ui.add(DragValue::new(&mut self.integration.guest_port).range(0..=65535));
                    ui.checkbox(&mut self.integration.udp, "UDP");
                    if ui.add_enabled(self.integration.guest_port != 0, Button::new("Add")).clicked() {
                        let Integration { host_port, guest_port, udp } = self.integration;
                        self.action(move |vm| {
                            ensure!(vm.power().is_editable(), "Power off the machine to change its forwarded ports.");
                            vm.forward_port(guest_port, (host_port != 0).then_some(host_port), udp, "").map(|_| ())
                        });
                    }
                });
            });
            if editable {
                ui.small("New rules listen on this computer only. Host port 0 picks a free port.");
            } else {
                ui.small("Power off the machine to edit forwarding rules.");
            }
        });
    }

    pub(super) fn integration_devices(&mut self, ui: &mut Ui, status: &Status) {
        let enabled = status.config.usb || status.game_mouse;
        if ui
            .add_enabled(enabled, Button::new("Optimize mouse for games").selected(status.game_mouse))
            .on_disabled_hover_text("The virtual machine needs a USB controller.")
            .clicked()
        {
            let on = !status.game_mouse;
            self.action(move |vm| vm.set_game_mouse(on));
            ui.close_menu();
        }
        let commands = ssh_commands(status);
        if commands.is_empty() {
            ui.add_enabled(false, Button::new("Copy SSH command"))
                .on_disabled_hover_text("Requires a guest address or a loopback TCP forward to guest port 22.");
        } else {
            ui.menu_button("Copy SSH command", |ui| {
                for command in commands {
                    if ui.button(&command).clicked() {
                        ui.ctx().copy_text(command);
                        ui.close_menu();
                    }
                }
            });
        }
        let guest = catalog::guest(&status.config.guest, status.config.arch);
        let software = Software {
            tools: std::env::current_exe().ok().and_then(|exe| exe.parent().map(Path::to_owned)).unwrap_or_default(),
            virtio_iso: self.root.join("virtio-win.iso"),
        };
        let executable =
            if guest.arch == Arch::Aarch64 { "emupilot-tools-arm64.exe" } else { "emupilot-tools-x64.exe" };
        let missing = if guest.family != Family::Windows {
            Some("Install qemu-guest-agent using the guest's package manager.")
        } else if !software.tools.join(executable).is_file() {
            Some("Place the matching Windows EmuPilot Tools executable next to the workstation.")
        } else if !software.virtio_iso.is_file() {
            Some("Place the Windows driver disc (virtio-win.iso) in the EmuPilot library folder.")
        } else {
            None
        };
        if ui
            .add_enabled(missing.is_none(), Button::new("Install EmuPilot Tools"))
            .on_disabled_hover_text(missing.unwrap_or_default())
            .clicked()
            && let Some(vm) = self.vm()
        {
            self.run(move || {
                vm.insert_drive(&setup::fat_volume("EMUPILOT", &setup::guest_software(guest, &software)?)?)?;
                Ok(Reply::Notice("In Windows, open the EMUPILOT drive and run EmuPilot/setup.cmd.".into()))
            });
            ui.close_menu();
        }
    }
}

pub(super) fn announce_shared_folders(vm: &Vm) -> Result<()> {
    let status = vm.status();
    if status.guest.tools.is_none() || !status.power.is_live() {
        return Ok(());
    }
    let shared = &status.config.options.shared_folders;
    let enabled = shared.active().next().is_some();
    vm.send_tools(&HostMessage::SharedFolders { enabled, map_drive: shared.map_drive, port: 0 }, &[])
}

fn ssh_commands(status: &Status) -> Vec<String> {
    let mut commands = vec![];
    for nic in status.config.nics.iter().filter(|nic| nic.network == Network::Nat) {
        for rule in &nic.forwards {
            if !rule.udp && rule.guest_port == 22 && matches!(rule.host_ip.as_str(), "" | "127.0.0.1" | "0.0.0.0") {
                let command = format!("ssh -p {} 127.0.0.1", rule.host_port);
                if !commands.contains(&command) {
                    commands.push(command);
                }
            }
        }
    }
    for address in &status.guest.addresses {
        if let Ok(address) = address.parse::<IpAddr>() {
            commands.push(format!("ssh {address}"));
        }
    }
    commands
}
