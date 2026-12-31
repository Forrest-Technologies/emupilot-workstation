//! Virtual machines as a whole: what there is, making them, power, snapshots.

use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result, bail, ensure};
use emupilot_core::agents::Right;
use emupilot_core::catalog::{self, EasyInstall, Family, GUESTS, Guest};
use emupilot_core::cloud;
use emupilot_core::host::Accel;
use emupilot_core::iso;
use emupilot_core::library::{NewDisk, NewVm, free_name};
use emupilot_core::model::{
    AccelChoice, Arch, Disk, DriveKind, Media, MediaDrive, Network, NicModel, PortForward, SharedFolder, validate_name,
};
use emupilot_core::remote::Reach;
use emupilot_core::setup::{self, Account, Answers};
use emupilot_core::snapshot::Snapshot;
use emupilot_core::vm::{Power, Vm, explain_blocker};
use emupilot_tools_proto::HostMessage;
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{Value, json};

use super::{Call, Effect, Reply, Tool, sources, tool, visible, when, yes};
use crate::Host;

pub fn tools() -> Vec<Tool> {
    vec![
        tool(
            "list_vms",
            "List virtual machines",
            "Lists the virtual machines with their state, their addresses, and whether commands can be run inside \
             them (`commands`). Also describes this computer, where new ones can be made.",
            Effect::Looks,
            list,
        ),
        tool(
            "get_vm",
            "Describe a virtual machine",
            "Shows the hardware, disks, network, forwarded ports, snapshots and shared folders of a virtual machine, \
             and with `log_lines` the end of QEMU's log, which helps when it does not start.",
            Effect::Looks,
            get,
        ),
        tool(
            "create_vm",
            "Create a virtual machine",
            "Creates a virtual machine and starts it. Four ways to get a system into it:\n\
             - `guest` with `user`: downloads the official image of a Linux distribution, checks it, and is ready \
             within minutes. The best way to a Linux. There are debian, ubuntu, fedora, rhel (AlmaLinux), opensuse \
             and alpine, each with -arm64 or -x64, and arch-x64.\n\
             - `iso` with `user`: installs Windows, Ubuntu, Fedora or RHEL without questions, which takes a while.\n\
             - `disk_image`: copies an installed system. `user` works with the cloud images of Linux distributions.\n\
             - `iso` alone: starts from the disc, to be installed or used by hand.\n\
             Wait with set_power (action wait) until the guest is ready for commands. Files can be https links, which \
             are downloaded once and kept. Guests for the processor of this computer run at full speed where it has a \
             hypervisor. Others are emulated, which is slow.",
            Effect::Changes,
            create,
        ),
        tool(
            "change_vm",
            "Change a virtual machine",
            "Changes settings. Name, description, disc, network connection, shared folders and resolution can change \
             while the virtual machine runs. Memory, processors, disks, kind of network, network adapter and \
             emulation need it powered off.",
            Effect::Changes,
            change,
        ),
        tool(
            "compact_disk",
            "Compact a virtual disk",
            "Reclaims unused host space in a disk of a powered-off virtual machine without snapshots. \
             Use the disk ID from get_vm. Reports bytes used before and after, and bytes saved.",
            Effect::Changes,
            compact_disk,
        ),
        tool(
            "set_power",
            "Start, stop or wait for a virtual machine",
            "Starts, stops, restarts, pauses or suspends a virtual machine, or waits for it.\n\
             shut_down and restart ask the guest; power_off and reset are like pulling the plug. suspend keeps the \
             memory on disk, where the accelerator can do that. wait only waits until the guest is ready for \
             commands.",
            Effect::Destroys,
            set_power,
        ),
        tool(
            "snapshots",
            "Work with snapshots",
            "Lists, takes, reverts to, deletes and renames snapshots. Reverting discards everything since that \
             snapshot; the virtual machine is off afterwards unless `start` is set or the snapshot has its memory.",
            Effect::Destroys,
            snapshots,
        ),
        tool(
            "clone_vm",
            "Clone a virtual machine",
            "Copies a virtual machine. A linked clone is made from a snapshot in a moment and only stores what \
             differs. Without `snapshot` the current state is copied completely, which needs the machine powered off.",
            Effect::Changes,
            clone,
        ),
        tool(
            "delete_vm",
            "Delete a virtual machine",
            "Powers a virtual machine off and deletes it with its disks and snapshots. This cannot be undone.",
            Effect::Destroys,
            delete,
        ),
        tool(
            "forward_port",
            "Forward a port to a guest",
            "Makes a port of the guest reachable on 127.0.0.1 of this computer, also while it runs, and says which one \
             it got there. Needed because guests behind NAT cannot be reached from here directly.",
            Effect::Changes,
            forward,
        ),
    ]
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Nothing {}

/// Whether commands can be run inside a guest, in a few words.
fn commands(vm: &Vm) -> &'static str {
    match vm.reach() {
        Ok(Reach::Tools) => "ready (EmuPilot Tools)",
        Ok(Reach::Agent) => "ready (qemu-guest-agent)",
        Err(_) if vm.power() == Power::Running => "not ready (starting, or without EmuPilot Tools or agent)",
        Err(_) => "not ready",
    }
}

pub fn summary(vm: &Vm) -> Value {
    let status = vm.status();
    let guest = catalog::guest(&status.config.guest, status.config.arch);
    let mut all = json!({
        "name": status.config.name,
        "id": status.config.id,
        "power": status.power.label(),
        "guest": guest.name,
        "commands": commands(vm),
    });
    if !status.config.description.is_empty() {
        all["description"] = status.config.description.into();
    }
    if !status.guest.addresses.is_empty() {
        all["addresses"] = status.guest.addresses.into();
    }
    if !status.guest.os.is_empty() {
        all["running"] = status.guest.os.into();
    }
    if status.accel == Some(Accel::Tcg) {
        all["emulated"] = true.into();
    }
    if let Some(activity) = status.activity {
        all["busy"] = activity.label.into();
    }
    all
}

fn list(call: &Call, _: Nothing) -> Result<Reply> {
    let env = call.host().env();
    let vms: Vec<_> = visible(call.host()).iter().map(|vm| summary(vm)).collect();
    let mut all = json!({ "virtual_machines": vms });
    // Of use to those who can make new ones. An app that brings its own QEMU would also say that there is none.
    if call.host().offers("create_vm") {
        all["this_computer"] = json!({
            "processor": Arch::HOST.label(),
            "logical_processors": env.host.cpus(),
            "most_memory_for_a_guest_mb": env.host.max_guest_memory_mib(),
            "qemu": env.qemu().map_or_else(|e| format!("{e:#}"), |q| q.version_text()),
        });
    }
    Reply::json(&all)
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Get {
    /// Name or id of the virtual machine. Not needed while only one is running.
    vm: Option<String>,
    /// How many lines from the end of the log to include.
    #[serde(default)]
    log_lines: usize,
}

fn get(call: &Call, input: Get) -> Result<Reply> {
    let vm = call.vm(input.vm.as_deref(), "Looking at its settings", false)?;
    let mut all = summary(&vm);
    if let (Some(all), Value::Object(more)) = (all.as_object_mut(), details(&vm)) {
        all.extend(more);
    }
    let reply = Reply::json(&all)?;
    if input.log_lines == 0 {
        return Ok(reply);
    }
    let end = end_of_log(&vm, input.log_lines);
    Ok(reply.and_text(if end.is_empty() { "The log is empty.".into() } else { end }))
}

pub fn end_of_log(vm: &Vm, lines: usize) -> String {
    let log = std::fs::read(vm.log_file()).unwrap_or_default();
    let log = String::from_utf8_lossy(&log);
    let all: Vec<_> = log.lines().collect();
    all[all.len().saturating_sub(lines)..].join("\n")
}

fn details(vm: &Vm) -> Value {
    let status = vm.status();
    let c = &status.config;
    let disk = |d: &Disk| {
        let mut disk = json!({ "id": d.id, "bus": d.bus.label(), "file": d.file });
        if let Ok(info) = vm.disk_info(&d.file) {
            disk["size_gb"] = json!(info.virtual_size >> 30);
            disk["compressed"] = d.compressed.is_some().into();
            disk["used_gb"] = json!((info.actual_size as f64 / f64::from(1 << 30) * 10.0).round() / 10.0);
        }
        disk
    };
    let forwarded = |f: &PortForward| {
        let kind = if f.udp { "udp" } else { "tcp" };
        format!("{kind} 127.0.0.1:{} to port {} of the guest", f.host_port, f.guest_port)
    };
    let nic = |n: &emupilot_core::model::Nic| {
        json!({
            "id": n.id,
            "network": n.network.label(),
            "adapter": n.model.id(),
            "adapter_name": n.model.label(),
            "mac": n.mac,
            "connected": n.connect_at_power_on,
            "forwarded_ports": n.forwards.iter().map(forwarded).collect::<Vec<_>>(),
        })
    };
    let drive = |d: &MediaDrive| json!({ "id": d.id, "kind": d.kind.label(), "media": d.media });
    let mut all = json!({
        "folder": vm.folder(),
        "architecture": c.arch.label(),
        "processors": c.cpu.total(),
        "memory_mb": c.memory_mib,
        "firmware": c.firmware,
        "acceleration": c.accel,
        "disks": c.disks.iter().map(disk).collect::<Vec<_>>(),
        "drives": c.drives.iter().map(drive).collect::<Vec<_>>(),
        "network_adapters": c.nics.iter().map(nic).collect::<Vec<_>>(),
        "shared_folders": c.options.shared_folders.active().collect::<Vec<_>>(),
        "snapshots": tree(vm),
    });
    if let Some(session) = vm.session() {
        let (width, height) = session.display.size();
        all["screen"] = json!({ "width": width, "height": height });
    }
    if let Some(blocker) = &status.state_blocker {
        all["cannot_suspend"] = explain_blocker(blocker).into();
    }
    all
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct CompactDisk {
    /// Name or ID of the virtual machine.
    vm: Option<String>,
    /// Disk ID from get_vm, for example disk0.
    disk: String,
}

fn compact_disk(call: &Call, input: CompactDisk) -> Result<Reply> {
    let vm = call.vm(input.vm.as_deref(), "Compacting a disk", true)?;
    call.is_wanted()?;
    call.tell("Compacting the disk");
    let (before, after) = vm.compact_disk_cancellable(&input.disk, &call.gone)?;
    Reply::json(&json!({
        "disk": input.disk,
        "bytes_before": before,
        "bytes_after": after,
        "bytes_saved": before.saturating_sub(after),
    }))
}

// ---- New ones ------------------------------------------------------------------------------------------

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Create {
    /// Name of the virtual machine and of its folder.
    name: String,
    /// Operating system, such as windows11-arm64, ubuntu-arm64, debian-arm64, fedora-arm64, alpine-arm64, linux-arm64,
    /// or the same with -x64. Older and smaller ones too: windows-xp, dos, reactos, haiku-x64, templeos, and
    /// other-old-pc for any system that expects IDE disks and a PS/2 mouse. A wrong name lists all of them.
    /// Recognized by the label of `iso` when left out.
    guest: Option<String>,
    /// Full path of a disc image on this computer, or an https link to one.
    iso: Option<String>,
    /// The same for a floppy. The guest starts from it before anything else.
    floppy: Option<String>,
    /// The same for a disk image, such as qcow2, vmdk, vhdx, brimg or raw. It is copied.
    disk_image: Option<String>,
    /// Size of the disk. With `disk_image`, at least this.
    disk_gb: Option<u64>,
    /// Keep the disk compressed, which saves most of its space. Reading is a little slower, and what the guest
    /// writes is compressed after it is powered off.
    #[serde(default)]
    compress_disk: bool,
    /// Memory in MB. The default suits the guest.
    memory_mb: Option<u64>,
    /// Number of processors.
    cpus: Option<u32>,
    /// `nat` (default), `host_only`, `lan:NAME` for a network shared with other virtual machines, or `none`.
    network: Option<String>,
    /// Kind of network adapter, if the system has no driver for the usual one of its guest: virtio, e1000e, e1000,
    /// igb, vmxnet3, rtl8139 or usb-net, and for PCs also pcnet, ne2k-pci, ne2k-isa, i82559er, tulip and
    /// e1000-82545em. A wrong name lists them with what each is for.
    network_adapter: Option<String>,
    /// The user to create in the guest, with administrator rights.
    user: Option<User>,
    /// Emulate the processor even if the guest could run on the real one. Slow, but then `processor` can also change
    /// registers and watch memory.
    #[serde(default)]
    emulate: bool,
    /// Whether to power it on right away.
    #[serde(default = "yes")]
    start: bool,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct User {
    /// Name to sign in with. For Linux in lowercase, and not root.
    name: String,
    /// Password. Linux needs one.
    #[serde(default)]
    password: String,
    /// Public SSH key that may sign in. Not with `iso`.
    #[serde(default)]
    ssh_key: String,
    /// Windows edition: Pro (default), Home, Education or Enterprise.
    #[serde(default)]
    edition: String,
    /// Windows product key, if the installation is to be activated.
    #[serde(default)]
    product_key: String,
}

fn find_guest(id: Option<&str>, label: Option<&str>, image: bool) -> Result<&'static Guest> {
    let known = || format!("Known ones are {}.", GUESTS.iter().map(|g| g.id).collect::<Vec<_>>().join(", "));
    match id {
        Some(id) => GUESTS
            .iter()
            .find(|g| g.id.eq_ignore_ascii_case(id.trim()))
            .with_context(|| format!("There is no guest '{id}'. {}", known())),
        None => label.and_then(catalog::detect).with_context(|| {
            let what = if image { "A disk image does not say what is on it." } else { "The disc was not recognized." };
            format!("{what} Say in `guest` which system it is. {}", known())
        }),
    }
}

/// The adapter with this name, among those that a machine of this kind can have.
fn adapter(name: &str, arch: Arch) -> Result<NicModel> {
    NicModel::named(name, arch).with_context(|| {
        let known: Vec<_> = NicModel::choices(arch).iter().map(|m| format!("{}: {}", m.id(), m.label())).collect();
        format!("A machine with {} has no network adapter '{name}'. It can have:\n{}", arch.label(), known.join("\n"))
    })
}

fn network(name: &str) -> Result<Option<Network>> {
    Ok(Some(match name.trim() {
        "nat" => Network::Nat,
        "host_only" => Network::HostOnly,
        "none" => return Ok(None),
        other => match other.strip_prefix("lan:").map(str::trim).filter(|n| !n.is_empty()) {
            Some(name) => Network::LanSegment(name.to_owned()),
            None => bail!("There is no network '{other}'. Use nat, host_only, lan:NAME or none."),
        },
    }))
}

fn check_size(host: &emupilot_core::host::Host, memory: Option<u64>, cpus: Option<u32>) -> Result<()> {
    let most = host.max_guest_memory_mib();
    ensure!(memory.is_none_or(|m| (4..=most).contains(&m)), "Memory has to be between 4 and {most} MB.");
    ensure!(cpus.is_none_or(|c| (1..=host.cpus()).contains(&c)), "This computer has {} processors.", host.cpus());
    Ok(())
}

fn check_disk(gib: u64) -> Result<u64> {
    ensure!((1..=65_536).contains(&gib), "A disk has between 1 and 65536 GB.");
    Ok(gib)
}

fn create(call: &Call, input: Create) -> Result<Reply> {
    call.host().allow(&call.caller, &Right::Create)?;
    let env = call.host().env();
    let qemu = env.qemu()?;
    let name = input.name.trim();
    validate_name(name)?;
    check_size(&env.host, input.memory_mb, input.cpus)?;
    // Whatever is wrong with the rest is said before anything is downloaded.
    if let Some(id) = &input.guest {
        find_guest(Some(id), None, false)?;
    }
    if let Some(user) = input.user.as_ref().filter(|_| input.iso.is_none()) {
        let account = Account { user: user.name.clone(), password: user.password.clone(), ..Account::default() };
        account.check(EasyInstall::Ubuntu)?;
    }
    input.network.as_deref().map(network).transpose()?;
    check_disk(input.disk_gb.unwrap_or(1))?;
    let parent = env.prefs.lock().unwrap().vm_folder();
    if parent.join(name).exists() {
        let free = free_name(&parent, name);
        bail!("There is already a folder '{name}' in {}. '{free}' is free.", parent.display());
    }
    let iso = input.iso.as_deref().map(|p| sources::file(call, p, false)).transpose()?;
    let floppy = input.floppy.as_deref().map(|p| sources::file(call, p, true)).transpose()?;
    let label = iso.as_deref().and_then(iso::volume_label);
    let image = input.disk_image.as_deref().map(|p| sources::file(call, p, false)).transpose()?;
    let guest = find_guest(input.guest.as_deref(), label.as_deref(), image.is_some())?;
    let image = match (image, cloud::of(guest.id)) {
        (None, Some(ready)) if input.user.is_some() && iso.is_none() => Some(sources::ready(call, ready)?),
        (image, _) => image,
    };
    let easy = input.user.is_some() && image.is_none();
    if easy {
        ensure!(
            iso.is_some(),
            "There is no image of {} to download, so `user` needs a disc to install from (`iso`) or an installed \
             system (`disk_image`).",
            guest.name
        );
        ensure!(
            guest.easy_install != EasyInstall::None,
            "{} cannot be installed without questions. {}, or leave out `user`.",
            guest.name,
            if cloud::of(guest.id).is_some() { "Leave out `iso`" } else { "Use its cloud image as `disk_image`" }
        );
    }

    let mut vm = NewVm::recommended(guest, name, parent.join(name), env.host.cpus());
    vm.memory_mib = input.memory_mb.unwrap_or_else(|| env.host.suits(guest));
    vm.cpu.cores = input.cpus.unwrap_or(vm.cpu.cores);
    let gib = check_disk(input.disk_gb.unwrap_or(guest.disk_gib))?;
    vm.disk = match image {
        Some(from) => NewDisk::Copy { from, min_gib: gib },
        None => NewDisk::Create { gib, preallocate: false },
    };
    vm.compressed = input.compress_disk;
    if let Some(iso) = &iso {
        vm.media = Media::Image(iso.to_string_lossy().into_owned());
    }
    if let Some(name) = &input.network {
        vm.network = network(name)?;
    }
    if let Some(name) = &input.network_adapter {
        vm.nic_model = adapter(name, guest.arch)?;
    }
    vm.disk_bus = setup::recommended_bus(guest, easy);
    let answers = input.user.map(|user| answers(call.host(), user, label.unwrap_or_default()));
    let software = (easy && guest.easy_install == EasyInstall::Windows).then(|| call.host().software()).transpose()?;
    call.is_wanted()?;
    call.tell("Creating the virtual machine");
    let file = setup::build(vm, &qemu, answers.as_ref(), software.as_ref())?;
    let vm = call.host().add(&call.caller, &file)?;
    if input.emulate {
        vm.edit(true, |c| c.accel = AccelChoice::Emulated)?;
    }
    if let Some(floppy) = floppy {
        insert(&vm, DriveKind::Floppy, Media::Image(floppy.to_string_lossy().into_owned()))?;
    }
    if input.start {
        call.host().start(&vm, false).with_context(|| format!("'{name}' was created, but could not be powered on"))?;
    }
    Reply::json(&summary(&vm))
}

fn answers(host: &dyn Host, user: User, media_label: String) -> Answers {
    let (locale, time_zone) = host.region();
    Answers {
        account: Account { full_name: String::new(), user: user.name, password: user.password, auto_logon: true },
        edition: user.edition,
        product_key: user.product_key,
        media_label,
        locale,
        time_zone,
        ssh_key: user.ssh_key,
    }
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Clone {
    /// Name or id of the virtual machine to copy.
    vm: Option<String>,
    /// Name of the copy.
    name: String,
    /// Name or id of the snapshot to copy.
    snapshot: Option<String>,
    /// Copy a snapshot completely instead of making a linked clone.
    #[serde(default)]
    full: bool,
    /// Whether to power the copy on.
    #[serde(default)]
    start: bool,
}

fn clone(call: &Call, input: Clone) -> Result<Reply> {
    let vm = call.vm(input.vm.as_deref(), "Cloning it", false)?;
    call.host().allow(&call.caller, &Right::Create)?;
    let snapshot = input.snapshot.as_deref().map(|s| find_snapshot(&vm, s)).transpose()?;
    let parent = call.host().env().prefs.lock().unwrap().vm_folder();
    let linked = snapshot.is_some() && !input.full;
    let file = vm.clone_to(snapshot.map(|s| s.id), linked, input.name.trim(), &parent)?;
    let copy = call.host().add(&call.caller, &file)?;
    if input.start {
        call.host().start(&copy, false)?;
    }
    Reply::json(&summary(&copy))
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Delete {
    /// Name or id of the virtual machine.
    vm: String,
}

fn delete(call: &Call, input: Delete) -> Result<Reply> {
    let vm = call.find(Some(&input.vm))?;
    call.host().allow(&call.caller, &Right::Delete(vm.id))?;
    call.host().notice(&call.caller, &vm, "Deleting it", true)?;
    let name = vm.name();
    if vm.power().is_live() {
        vm.power_off()?;
    }
    call.host().delete(&vm)?;
    Ok(Reply::text(format!("'{name}' was deleted.")))
}

// ---- Settings ------------------------------------------------------------------------------------------

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Change {
    /// Name or id of the virtual machine. Not needed while only one is running.
    vm: Option<String>,
    /// New name.
    name: Option<String>,
    /// Notes about it, which the user sees as well.
    description: Option<String>,
    /// Memory in MB.
    memory_mb: Option<u64>,
    /// Number of processors.
    cpus: Option<u32>,
    /// Full path on this computer of the disc image to insert, or an https link to one. An empty text ejects the disc.
    iso: Option<String>,
    /// The same for a floppy.
    floppy: Option<String>,
    /// Adds an empty disk of this size.
    add_disk_gb: Option<u64>,
    /// Makes the first disk this large. Impossible while there are snapshots. The guest has to extend its partition.
    grow_disk_gb: Option<u64>,
    /// Compresses all disks, whatever their format, or turns them back into ordinary ones. They stay compressed while
    /// the machine is used. Needs it powered off and without snapshots, and can take minutes.
    compress_disks: Option<bool>,
    /// `nat`, `host_only`, or `lan:NAME` for a network shared with other virtual machines.
    network: Option<String>,
    /// Another kind of network adapter, as for create_vm. The guest sees new hardware and needs a driver for it.
    network_adapter: Option<String>,
    /// Plugs the network cable in or out.
    connected: Option<bool>,
    /// Emulate the processor even if the guest could run on the real one.
    emulate: Option<bool>,
    /// Width and height the guest's screen should have.
    resolution: Option<[u32; 2]>,
    /// Shares a folder of this computer with a Windows guest.
    share_folder: Option<Share>,
    /// Name of a shared folder to share no longer.
    unshare_folder: Option<String>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Share {
    /// Full path of the folder on this computer.
    path: String,
    /// How the guest sees it. The name of the folder when left out.
    name: Option<String>,
    /// Whether the guest may change files in it.
    #[serde(default)]
    write: bool,
}

fn change(call: &Call, input: Change) -> Result<Reply> {
    let vm = call.vm(input.vm.as_deref(), "Changing its settings", true)?;
    check_size(&call.host().env().host, input.memory_mb, input.cpus)?;
    if let Some(name) = input.name.as_deref().map(str::trim) {
        validate_name(name)?;
        vm.edit(false, |c| c.name = name.to_owned())?;
    }
    if let Some(description) = input.description {
        vm.edit(false, |c| c.description = description)?;
    }
    if input.memory_mb.is_some() || input.cpus.is_some() || input.emulate.is_some() {
        vm.edit(true, |c| {
            c.memory_mib = input.memory_mb.unwrap_or(c.memory_mib);
            if let Some(cpus) = input.cpus {
                (c.cpu.sockets, c.cpu.cores) = (1, cpus);
            }
            if let Some(emulate) = input.emulate {
                c.accel = if emulate { AccelChoice::Emulated } else { AccelChoice::Auto };
            }
        })?;
    }
    for (kind, image) in [(DriveKind::Disc, input.iso), (DriveKind::Floppy, input.floppy)] {
        let Some(image) = image else { continue };
        let media = match image.trim() {
            "" => Media::None,
            path => {
                let path = sources::file(call, path, kind == DriveKind::Floppy)?;
                Media::Image(path.to_string_lossy().into_owned())
            }
        };
        insert(&vm, kind, media)?;
    }
    if let Some(gib) = input.add_disk_gb {
        check_disk(gib)?;
        ensure!(vm.power().is_editable(), "The virtual machine must be powered off to change its hardware.");
        let file = vm.create_disk(gib, false)?;
        vm.edit(true, |c| {
            let id = (0..).map(|n| format!("disk{n}")).find(|id| c.disks.iter().all(|d| d.id != *id)).unwrap();
            let bus = c.disks.first().map_or(catalog::guest(&c.guest, c.arch).disk_bus, |d| d.bus);
            c.disks.push(Disk { id, file, bus, independent: false, compressed: None });
        })?;
    }
    if let Some(gib) = input.grow_disk_gb {
        let disk = vm.status().config.disks.first().map(|d| d.id.clone());
        vm.expand_disk(&disk.context("This virtual machine has no disk.")?, check_disk(gib)? << 30)?;
    }
    if let Some(compress) = input.compress_disks {
        for disk in vm.status().config.disks.iter().filter(|d| d.compressed.is_some() != compress) {
            if compress { vm.compress_disk(&disk.id)? } else { vm.decompress_disk(&disk.id)? }
        }
    }
    if input.network.is_some() || input.connected.is_some() || input.network_adapter.is_some() {
        let config = vm.status().config;
        let nic = config.nics.first().cloned().context("This virtual machine has no network adapter.")?;
        if let Some(name) = &input.network_adapter {
            let wanted = adapter(name, config.arch)?;
            if wanted != nic.model {
                vm.edit(true, |c| c.nics[0].model = wanted)?;
            }
        }
        if let Some(name) = &input.network {
            let wanted = network(name)?.context("Use `connected` to take the virtual machine off the network.")?;
            if wanted != nic.network {
                vm.edit(true, |c| c.nics[0].network = wanted)?;
            }
        }
        if let Some(connected) = input.connected {
            vm.set_nic_connected(&nic.id, connected)?;
        }
    }
    if let Some(name) = input.unshare_folder {
        let shared = vm.status().config.options.shared_folders.folders;
        ensure!(shared.iter().any(|f| f.name == name), "No folder is shared as '{name}'.");
        vm.edit(false, |c| c.options.shared_folders.folders.retain(|f| f.name != name))?;
    }
    if let Some(share) = input.share_folder {
        share_folder(call, &vm, share)?;
    }
    if let Some([width, height]) = input.resolution {
        ensure!((640..=7680).contains(&width) && (480..=4320).contains(&height), "This is no usable resolution.");
        resize(&vm, width as usize, height as usize)?;
    }
    Reply::json(&summary(&vm))
}

/// Puts a medium into the first drive for it, which is added when the machine is off and has none.
fn insert(vm: &Vm, kind: DriveKind, media: Media) -> Result<()> {
    let config = vm.status().config;
    let drive = match config.drives.iter().find(|d| d.kind == kind) {
        Some(drive) => drive.id.clone(),
        None if media == Media::None => return Ok(()),
        None => {
            let what = format!("This virtual machine has no {} drive", kind.label());
            ensure!(vm.power().is_editable(), "{what}. It gets one when it is powered off.");
            let id = config.free_id(if kind == DriveKind::Floppy { "floppy" } else { "cd" });
            let drive = MediaDrive { kind, ..MediaDrive::disc(&id, Media::None) };
            vm.edit(true, |c| c.drives.push(drive))?;
            id
        }
    };
    let connected = media != Media::None;
    vm.set_media(&drive, media, connected)
}

fn share_folder(call: &Call, vm: &Arc<Vm>, share: Share) -> Result<()> {
    let config = vm.status().config;
    let windows = catalog::guest(&config.guest, config.arch).family == Family::Windows;
    ensure!(windows, "Only Windows guests can use shared folders. Use copy_files instead.");
    let path = call.local(&share.path, share.write)?;
    ensure!(path.is_dir(), "'{}' is not a folder on this computer.", path.display());
    let name = share.name.or_else(|| path.file_name().map(|n| n.to_string_lossy().into_owned()));
    let name = name.context("Give the shared folder a name.")?;
    ensure!(emupilot_core::shares::is_plain_name(&name), "'{name}' cannot be the name of a shared folder.");
    let folder = SharedFolder {
        name: name.clone(),
        path: path.to_string_lossy().into_owned(),
        read_only: !share.write,
        enabled: true,
    };
    vm.edit(false, |c| {
        let shared = &mut c.options.shared_folders;
        if !shared.enabled {
            // Turning them on must not bring back what the user shared some other time.
            shared.folders.iter_mut().for_each(|f| f.enabled = false);
            shared.enabled = true;
        }
        shared.folders.retain(|f| !f.name.eq_ignore_ascii_case(&name));
        shared.folders.push(folder);
    })
}

fn resize(vm: &Vm, width: usize, height: usize) -> Result<()> {
    let session = vm.session().context("The virtual machine is not powered on.")?;
    let (width, height) = session.display.fit(width, height);
    // Display drivers that do not follow the virtual GPU are asked through EmuPilot Tools.
    let asked = vm.send_tools(&HostMessage::SetResolution { width: width as u32, height: height as u32 }, &[]);
    if session.display.can_resize() {
        session.display.request_size(width, height, 96);
        return Ok(());
    }
    asked.context("This guest has no driver that could change the resolution")
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Forward {
    /// Name or id of the virtual machine. Not needed while only one is running.
    vm: Option<String>,
    /// Port of the guest, such as 22 or 3389.
    guest_port: u16,
    /// Port of this computer. Any free one when left out.
    host_port: Option<u16>,
    /// UDP instead of TCP.
    #[serde(default)]
    udp: bool,
    /// Stops forwarding to this port of the guest.
    #[serde(default)]
    stop: bool,
}

fn forward(call: &Call, input: Forward) -> Result<Reply> {
    let vm = call.vm(input.vm.as_deref(), "Forwarding ports", true)?;
    let guest = input.guest_port;
    if input.stop {
        let nics = vm.status().config.nics;
        let all = nics.iter().flat_map(|n| &n.forwards).filter(|f| f.guest_port == guest && f.udp == input.udp);
        let ports: Vec<_> = all.map(|f| f.host_port).filter(|p| input.host_port.is_none_or(|h| h == *p)).collect();
        ensure!(!ports.is_empty(), "Port {guest} of the guest is not forwarded.");
        ports.iter().try_for_each(|p| vm.stop_forwarding(*p, input.udp))?;
        return Ok(Reply::text(format!("Port {guest} of the guest is not forwarded anymore.")));
    }
    let port = vm.forward_port(guest, input.host_port, input.udp, &format!("for {}", call.caller.name))?;
    Ok(Reply::text(format!("127.0.0.1:{port} of this computer leads to port {guest} of the guest.")))
}

// ---- Power ---------------------------------------------------------------------------------------------

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct SetPower {
    /// Name or id of the virtual machine. Not needed while only one is running.
    vm: Option<String>,
    /// What to do.
    action: PowerAction,
    /// How long to wait, in seconds: after start, resume, restart, reset and wait until the guest is ready for
    /// commands, after shut_down until it is off. The default is 60 for shut_down and wait, otherwise 0.
    wait_seconds: Option<u32>,
}

#[derive(Clone, Copy, PartialEq, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
enum PowerAction {
    Start,
    StartToFirmwareSetup,
    ShutDown,
    Restart,
    PowerOff,
    Reset,
    Pause,
    Resume,
    Suspend,
    Wait,
}

fn set_power(call: &Call, input: SetPower) -> Result<Reply> {
    use PowerAction::*;
    let looks = input.action == Wait;
    let vm = call.vm(input.vm.as_deref(), if looks { "Waiting for it" } else { "Controlling its power" }, !looks)?;
    let usual = if matches!(input.action, ShutDown | Wait) { 60 } else { 0 };
    let patience = Duration::from_secs(input.wait_seconds.unwrap_or(usual).min(3600) as u64);
    let before = vm.session();
    match input.action {
        Start if vm.power() == Power::Paused => vm.resume()?,
        Start => call.host().start(&vm, false)?,
        StartToFirmwareSetup => call.host().start(&vm, true)?,
        ShutDown => vm.shut_down_guest(false)?,
        Restart => vm.shut_down_guest(true)?,
        PowerOff => vm.power_off()?,
        Reset => vm.reset()?,
        Pause => vm.pause()?,
        Resume if vm.power() == Power::Suspended => call.host().start(&vm, false)?,
        Resume => vm.resume()?,
        Suspend => vm.suspend()?,
        Wait => ensure!(vm.power().is_live(), "The virtual machine is not powered on."),
    }
    let done = match input.action {
        ShutDown => call.until(patience, || Ok((vm.power() == Power::Off).then_some(())))?,
        Restart | Reset if !patience.is_zero() => {
            // It is still ready for a moment, before it goes down.
            let mut went_down = false;
            call.until(patience, || {
                let same = matches!((&before, vm.session()), (Some(old), Some(new)) if Arc::ptr_eq(old, &new));
                went_down |= !same || vm.reach().is_err();
                Ok((went_down && vm.reach().is_ok()).then_some(()))
            })?
        }
        Start | Resume | Wait => call.until(patience, || {
            ensure!(vm.power() != Power::Off, "The virtual machine has powered off.");
            Ok(vm.reach().is_ok().then_some(()))
        })?,
        _ => Some(()),
    };
    let mut all = summary(&vm);
    if done.is_none() && !patience.is_zero() {
        let note = match input.action {
            ShutDown => "The guest is still shutting down, or it ignores the request.",
            _ => "The guest is not ready for commands yet. Look at its screen, or wait longer.",
        };
        all["note"] = note.into();
    }
    Reply::json(&all)
}

// ---- Snapshots -----------------------------------------------------------------------------------------

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Snapshots {
    /// Name or id of the virtual machine. Not needed while only one is running.
    vm: Option<String>,
    /// What to do.
    action: SnapshotAction,
    /// Name or id of the snapshot to revert to, delete or rename.
    snapshot: Option<String>,
    /// Name for a new snapshot, or the new name.
    name: Option<String>,
    /// Notes about the snapshot.
    description: Option<String>,
    /// Powers the virtual machine on after reverting.
    #[serde(default)]
    start: bool,
}

#[derive(Clone, Copy, PartialEq, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
enum SnapshotAction {
    List,
    Take,
    Revert,
    Delete,
    Rename,
}

fn tree(vm: &Vm) -> Value {
    let all = vm.status().config.snapshots;
    let name = |id| all.items.iter().find(|s| Some(s.id) == id).map(|s| s.name.clone());
    let describe = |s: &Snapshot| {
        let mut item = json!({ "name": s.name, "id": s.id, "created": when(s.created) });
        if !s.description.is_empty() {
            item["description"] = s.description.clone().into();
        }
        if let Some(parent) = name(s.parent) {
            item["after"] = parent.into();
        }
        if s.memory.is_some() {
            item["with_memory"] = true.into();
        }
        if all.current == Some(s.id) {
            item["current"] = true.into();
        }
        item
    };
    all.items.iter().map(describe).collect()
}

fn find_snapshot(vm: &Vm, name: &str) -> Result<Snapshot> {
    let all = vm.status().config.snapshots.items;
    if let Some(found) = all.iter().find(|s| s.id.to_string().eq_ignore_ascii_case(name)) {
        return Ok(found.clone());
    }
    let same: Vec<_> = all.iter().filter(|s| s.name.eq_ignore_ascii_case(name.trim())).collect();
    match same.as_slice() {
        [one] => Ok((*one).clone()),
        [] => bail!("There is no snapshot '{name}'."),
        _ => bail!("Several snapshots are named '{name}'. Use the id."),
    }
}

fn snapshots(call: &Call, input: Snapshots) -> Result<Reply> {
    use SnapshotAction::*;
    let looks = input.action == List;
    let what = if looks { "Looking at snapshots" } else { "Working on snapshots" };
    let vm = call.vm(input.vm.as_deref(), what, !looks)?;
    let chosen = || find_snapshot(&vm, input.snapshot.as_deref().context("Name the `snapshot`.")?);
    match input.action {
        List => {}
        Take => {
            let all = vm.status().config.snapshots;
            let name = input.name.unwrap_or_else(|| all.suggest_name());
            let taken = all.items.iter().any(|s| s.name.eq_ignore_ascii_case(name.trim()));
            ensure!(!taken, "There is already a snapshot named '{name}'.");
            vm.take_snapshot(name.trim(), input.description.as_deref().unwrap_or_default(), false)?;
        }
        Revert => {
            call.host().revert(&vm, chosen()?.id)?;
            if input.start && !vm.power().is_live() {
                call.host().start(&vm, false)?;
            }
        }
        Delete => vm.delete_snapshot(chosen()?.id)?,
        Rename => {
            let old = chosen()?;
            let name = input.name.unwrap_or(old.name);
            vm.rename_snapshot(old.id, &name, &input.description.unwrap_or(old.description))?;
        }
    }
    Reply::json(&json!({ "power": vm.power().label(), "snapshots": tree(&vm) }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn guests_are_found_by_name_or_disc() {
        assert_eq!(find_guest(Some("Ubuntu-ARM64"), None, false).unwrap().id, "ubuntu-arm64");
        assert!(find_guest(None, Some("CCCOMA_A64FRE_EN-US_DV9"), false).unwrap().id.starts_with("windows11"));
        let unknown = find_guest(Some("beos"), None, false).unwrap_err().to_string();
        assert!(unknown.contains("debian-arm64"), "{unknown}");
        assert!(find_guest(None, None, true).is_err());
    }

    #[test]
    fn adapters_have_names_and_a_wrong_one_lists_them() {
        assert_eq!(adapter("PCnet", Arch::X86_64).unwrap(), NicModel::Pcnet);
        assert_eq!(adapter("ne2k_isa", Arch::X86_64).unwrap(), NicModel::Ne2kIsa);
        let unknown = adapter("pcnet", Arch::Aarch64).unwrap_err().to_string();
        assert!(unknown.contains("virtio: VirtIO") && !unknown.contains("pcnet: "), "{unknown}");
    }

    #[test]
    fn networks_have_names() {
        assert_eq!(network("nat").unwrap(), Some(Network::Nat));
        assert_eq!(network("lan: lab ").unwrap(), Some(Network::LanSegment("lab".into())));
        assert_eq!(network("none").unwrap(), None);
        assert!(network("bridged").is_err() && network("lan:").is_err());
    }
}
