# Workstation feature coverage

Use the [planning board](https://plan.forresttech.net/share/view/ce223a42-d38b-40ed-9e43-51e83853f507) for status. A feature needs matching Rust and Blood behavior and a test on each supported host before it counts as complete. The Rust application and the separate experimental Blood builds have different levels of native integration. A successful cross-build establishes that a package compiles. It does not exercise the native UI or hardware.

| Board items | Exercise on each applicable host | Evidence still needed |
| --- | --- | --- |
| 1–6, power and acceleration | Suspend and resume from the UI, reject incompatible memory before replacing disks, verify cancellation, pause, Tools hibernation and reattach | Windows ARM64 WHPX, installed guest wake, and a real guest matrix for KVM and HVF |
| 7–8, desktop integration | Scheduled snapshots and retention, loopback forwarding, game mouse, SSH, shared folders and Tools | Blood desktop folder handling and live setup media, Linux guest integration |
| 9–10, virtual TPM and networking | Snapshot, clone and export with device state, reachability on a prepared TAP or macOS bridge | TPM lifecycle and real bridged adapters on all desktop hosts |
| 11–15, Android | Physical device install, guest boot, input, TalkBack, sound, transfers and simultaneous machines | Physical-device coverage, native Blood integration and remaining mobile features |
| 16–18, storage and automation | Check overlay warnings, offline compaction and byte preservation, approvals and error recovery | Interruption tests, complete live MCP and native frontend comparisons |
| 20, host responsiveness | Concurrent launch, memory pressure, host interaction, detach, failed start, shutdown and reservation reuse | Repeatable real workload measurements for both runtimes on each host |

## Competitor comparisons

Compare the [VirtualBox manual](https://docs.oracle.com/en/virtualization/virtualbox/7.2/user/EN-VBOX-7-2-USER.pdf) and [Workstation Pro documentation](https://techdocs.broadcom.com/us/en/vmware-cis/desktop-hypervisors/workstation-pro/26H1/using-vmware-workstation-pro/configuring-and-managing-virtual-machines.html) against the actual application. These items remain open until the behavior and failure cases have been verified.

- EMUPILOT-21 — Start selected VMs automatically with the host
- EMUPILOT-22 — Encrypt VM storage and saved state
- EMUPILOT-23 — Attach physical USB devices and manage capture filters
- EMUPILOT-24 — Record guest display and audio
- EMUPILOT-25 — Support multiple guest displays and accelerated graphics
- EMUPILOT-26 — Provide authenticated remote guest consoles
- EMUPILOT-27 — Configure virtual networks and shared NAT services
- EMUPILOT-28 — Add unattended guest installation from ISO
- EMUPILOT-29 — Manage nested virtualization and CPU compatibility profiles
- EMUPILOT-30 — Manage running VM hardware changes
- EMUPILOT-31 — Connect host cameras and other peripheral devices
- EMUPILOT-32 — Organize machines into groups and run bulk actions

## Measuring host responsiveness

Run `python3 .github/host-latency.py --seconds 60` on the host before starting a disposable guest. Repeat during boot, steady use, a second launch and after shutdown. Keep foreground apps, power settings and guest workloads the same across builds. On Windows use `python` if that is the installed command.

Record the host CPU, RAM, guest resources, accelerator and build along with each result. Compare p95, p99, maximum wake-up delay and missed 20 ms ticks. One long stall contributes one delayed sample and multiple missed ticks. The probe creates no guest load. It measures scheduling delays only. Check pointer and keyboard response, available and committed memory, paging and disk queues alongside it. Stop the workload if interaction degrades. Do not deliberately exhaust physical memory. Use synthetic pressure inputs for admission and recovery limits.

Run the lifecycle tests with a disposable VM. Repeat detach and reconnect, cancel an operation, trigger a failed launch, then close all guests. Confirm no guest process, disk server or reservation persists after shutdown. Compare the same steps with a Rust guest and a Blood launcher sharing the same account.

### Windows process accounting

Run `./.github/host-processes.ps1` in PowerShell at each stage. With three to six MCP clients, check the per-process roles before counting machines. Each stdio client can have its own relay executable. A compressed disk server and a LAN switch can also use the workstation executable. Check that relays exit when the clients disconnect and that reopening a VM does not create another QEMU process.

The script prints role, process and parent IDs, private committed memory, resident working set and cumulative CPU time. It does not print command lines. Compare the change in CPU time over the same interval. Private commit and working set overlap, so do not add them. The configured guest RAM excludes emulator and host-side device buffers. QEMU and Vmmem figures can include unrelated workloads. The presence of VmmemWSL alone does not attribute that memory to EmuPilot.
