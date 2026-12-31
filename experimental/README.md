# Experimental Blood benchmarks

See the [checkpoint, gaps and resume checklist](STATUS.md).

Rust remains the application and the reference for behavior. The Blood executable is a
benchmark tool. Use disposable guest copies for all tests, including the native workstation. It cannot replace an installed copy of EmuPilot.

## Agent permissions

Keep the Blood workstation open and choose Review permissions to copy its MCP
configuration. The local relay uses the Blood workspace and a private Unix
socket. If you set `EMUPILOT_BLOOD_HOME`, pass the same variable to the client.
The preview supports read-only inventory (`list_vms`), machine settings
(`get_vm`), machine summaries, QEMU logs and screenshots. Use `log_lines`
with `get_vm` to include the end of the log. Blood refuses offline log
requests if multiple machine files share the directory. A background worker
measures local disk sizes and space used with qemu-img. A missing or unreadable
image still appears without measurements. Only one disk inquiry runs at a time.
The desktop relay also supports `compact_disk` with operating permission.
Choose a disk ID from `get_vm` on a powered-off VM without snapshots. The
operation rewrites the disk and reports bytes before and after compaction.
Rust and Blood coordinate disk work and VM launches on the same Unix account.
Wait for a busy operation to finish before trying again.
External disk paths, suspension blockers and legacy device defaults remain gaps.
As in Rust, machines set to Ask appear by name and ID. A settings or
resource read prompts for one-time approval. Deny hides the machine. Disable agent access
to hide all machines. Blood disables access after setting damaged preferences
aside.

The machine summary uses addresses from Tools and the QEMU guest agent. After
the agent opens its port, Blood waits one second before the first query and
polls every 15 seconds. Power and file operations take priority. A failed
query leaves the last known addresses in place until the VM shuts down.

Desktop launches rotate the previous QEMU log. During a session the application
reads the private stderr file and saves it with the command header on shutdown.
If archiving fails, it retains the private file and reports its path. Blood
declines offline log requests when the folder contains multiple configurations.
Screen reads request a fresh QEMU frame and apply the Rust MCP sizing rules in a worker.
The desktop accepts one capture at a time. Requests for the same live guest
can share that capture. The desktop stops waiting for the client after ten seconds.
If QEMU never replies, the capture slot stays reserved until that VM exits.
Cursor behavior still needs a live comparison. The desktop bridge serves up
to 16 clients. Requests are limited to 1 MiB, replies to 8 MiB, and queued
replies to 16 MiB across clients. It checks available queue space before
copying a shared screenshot into a reply. Both engines limit an MCP screen
copy to 32 megapixels (33,554,432 pixels). Rust allows up to 256 MiB of
simultaneous raw screen copies per process and 128 MiB of encoded screenshot
data per server, with at most 16 MiB in one response. Request fewer screenshots
per batch if the limit is reached.

The comparison suite exercises permissions with temporary files and machine
IDs. Blood refuses resolved paths that cannot be represented as UTF-8.

## Run

In an extracted benchmark archive run `python3 compare.py` with Python 3.10 or newer.
The macOS ARM64 archive also includes `./emupilot-blood`, a native Blood
workstation preview. Choose Create a machine (Ctrl+N) to select a guest, adjust
CPU, memory, storage and networking, and optionally attach an installation ISO.
Type a value beside a slider to set CPU cores, memory in MiB or disk size
in GiB. Valid values update immediately within the machine limits. Enter,
Escape and leaving the field display the last valid bounded value.
Create machine saves a new folder and opens the configuration. The default
destination is the Blood workspace. Preferences → Locations → Choose machine
folder changes the destination for new machines, the installed-image cache
and the initial destination in import review. The choice persists even when
tab restoration is off. Existing machines and workspace preferences stay in
place. Open and Scan still start at the workspace.
Choose QEMU folder in the same section selects a trusted installation
containing qemu-img. The path in `EMUPILOT_QEMU_BIN` overrides the
saved choice at startup. Without a choice the workstation checks the qemu
directory beside the executable, standard macOS locations and PATH entries. Relative paths use the
startup directory. A running VM retains its original QEMU folder for live disk operations.
Creation runs in a worker while the window shows
Working… and pauses further actions, including closing, as Rust does.

For a supported Linux guest, select Download installed, then enter the guest
user name and a disposable password. The preview uses curl over HTTPS and
verifies a new download against the distribution’s SHA-256 or SHA-512 checksum
before caching it under `.images`. If metadata is unavailable it uses the latest
cached image for that guest. As in Rust, previously cached images are trusted.
Keep the workspace and machine destination private. The cloud-init setup disk in the VM folder contains
the guest password in plain text. The masked password field supports typing, cursor
movement, drag and keyboard selection, deletion and explicit Cmd+V or Ctrl+V
paste while focused. Copy leaves the clipboard unchanged. Cut removes the
selection without exporting it. Select **Compress disk** to store the installed image in a compressed
base with a writable overlay.

Open a machine (Ctrl+O) selects a saved configuration. File → Scan for Virtual
Machines adds configurations from a folder. Both use the macOS chooser
through osascript. You can also pass a single configuration path to the window.

The preview keeps its library and preferences under `~/EmuPilot Blood`.
Override that directory with `EMUPILOT_BLOOD_HOME`. It discovers files in
the directory and its immediate children, then restores remembered paths
and open tabs. The Preferences checkbox controls tab restoration. Sidebar
and status visibility persist. The tab strip starts visible like Rust’s.
Headless renders skip persistence unless a Blood home is explicitly supplied.
To scan another library recursively at startup, launch with `EMUPILOT_BLOOD_LIBRARY="/path/to/folder" ./emupilot-blood`.
This scans six levels deep on startup and opens regular configuration files up
to 16 MiB. Only open trusted folders. Validation is partial and file links can
point outside the folder. Opening a configuration leaves it powered off.

Power on (Ctrl+B) runs the selected VM with the selected QEMU installation. Running a VM
can change its disks and create UEFI variables. The macOS preview supports
TCG and ARM64 HVF, a local RFB display, keyboard and pointer input, pause
and resume (Ctrl+Shift+P), guest shutdown, restart and confirmed forced power off.
Automatic on Unix checks the host CPU, KVM or Hypervisor.framework, and QEMU's
advertised accelerators. It retains TCG for unmarked Automatic memory images
and snapshots. Hardware saves record their accelerator and require it on resume. Older Blood previews could
use HVF automatically. Resume those saved guests with their original build
and shut them down before changing builds.
When sound is enabled, the Mac preview checks the selected QEMU binary for
CoreAudio, then SDL. It caches the choice per binary for this session.
Machine Settings (Ctrl+D) saves options in the machine file. The power-off
menu can leave disks as they are, take a named snapshot or revert to the
current snapshot. **Revert discards changes made since the snapshot.**
Restoring a snapshot that includes memory can restart the guest. Suspension
and unexpected exits skip these actions. A changed machine file cancels
a queued snapshot action.

Blood reads the machine’s existing AutoProtect settings. Once a minute the
workstation checks running guests for a scheduled snapshot. A successful
capture removes excess automatic snapshots in order of age. Manual snapshots
stay in the tree. The Schedule settings page is still missing. The QEMU test
invokes the scheduler directly and checks pause, interval, failed capture,
power state and retention.

Hardware Inspector shows QEMU registers, processors, devices, PCI, memory
map, disks and network while running or paused. Reports stay with their
machine and clear on stop. The comparison suite queries every view in both
power states. ARM64 guests using Hypervisor.framework must be paused for
registers and processor overview. Both workstations ask you to pause first
because a live register read can deadlock QEMU during a graphics reset.
Enter a zero-based CPU number to read its registers. PCI
devices lists controllers and their assigned address ranges, including
devices behind bridges. The detailed Memory map filters the address space
and sorts regions. Hardware objects follows the Rust limits of three levels
below /machine and 256 entries. Processor overview shows the active
accelerator and each CPU's program counter, stack pointer and register
count. Blood cannot yet step instructions or edit registers.

While powered off, Machine Settings can adjust cores per socket, memory,
sound, acceleration, graphics adapter, firmware and the x86 board. An IDE
disk requires the older board. Suspended guests must resume and shut down
before hardware changes. Reopen the machine if another editor changes its
hardware.

Choose **Import a machine** from Home or File to review a trusted VMX, OVF,
OVA or loose disk. Check the name, location, guest and firmware before choosing
**Import**. Escape dismisses the guest list first, then cancels the review.
Conversion creates a new folder with QCOW2 disks and opens the machine.
**Keep the disks compressed to save space** creates independent compressed
bases and writable QCOW2 overlays. Leave it unchecked for standalone disks.
Keep the source unchanged until conversion finishes. The destination must
support hard links. The desktop importer supports raw, QCOW2, standalone
sparse VMDK, VDI, VHD and VHDX. OVF disk references must be plain names.
The XML reader accepts a subset of XML and the archive reader expects plain
tar entries. Descriptor reads are limited to 16 MiB. Multipart
disks, external data and packaged backing chains are unsupported.

The powered-off machine view offers **Export** beside each disk and **Export
to OVF** below the disks. Choose a new filename for a standalone QCOW2 copy
or a parent folder for a new machine-named folder with an OVF descriptor and
stream-optimized VMDKs. Local QCOW2 layers are flattened. Raw and standalone
sparse VMDK, VDI and VHDX sources are also supported. Keep the source
unchanged during conversion. External data files and split VMDKs
remain unsupported. Single-disk export needs a destination with hard links.

To make an independent copy, power off the machine, enter a **Clone name**
below the export controls and choose **Clone**. The copy opens in a new tab
and uses the machine destination in Preferences. It gets a new ID and MAC
addresses. Disk layers are flattened. Firmware settings and local board files
are copied. Snapshots, saved memory and the setup disk stay with the original.
Linked copies require a snapshot. The comparison suite exercises full and
linked copies from snapshots through the Blood engine. The desktop Clone row
uses the current machine, as in Rust. Engine checks also copy frozen disks
while the source is paused or running. The separate snapshot selection
dialog, live independent disks and linked compressed clones remain open.
Blood rolls back if a board file would overwrite a cloned disk. Use a
destination that supports hard links.

**Delete from disk** asks for confirmation before permanently deleting a
powered-off or suspended machine. It removes the configuration first, then
local disks, snapshots, setup and board files, firmware state, logs and the
captures directory. External disks and unrelated files stay in place. An
existing linked clone blocks deletion. If cleanup fails after configuration
removal, the message lists the remaining files. Blood checks named local
compressed bases after removing the overlays. It retains a base when another
overlay still uses it or when a link, unreadable file or invalid configuration
prevents a reliable ownership check.

Full screen (Ctrl+Alt+Enter) keeps the console controls visible. Under View,
Stretch Guest keeps the aspect ratio by default. Fill window stretches both
axes. One pixel per pixel centers the guest and clips any excess at the edges.
Fit Window Now resizes the workstation around the guest. Fit Guest Now makes
a single resolution request even with automatic fitting disabled. Autofit
requests a resolution through EmuPilot Tools and, when supported, the RFB
server. The guest decides whether to accept it. When Tools reports window support, **Seamless** appears between **Files**
and **Devices**. The desktop sends the display scale when matching is enabled.
It lists the guest applications and windows, and opens a floating panel for
each visible guest window. Selecting Seamless again returns to the console.
Only the active guest can supply panel input and actions. Overlapping panels
that exceed the display decoder's combined pixel limit fall back to the
console. Native focus, stacking, and guest-side interaction still need testing.

Shutdown and restart try EmuPilot Tools first, then the QEMU guest agent.
Shutdown can fall back to the virtual power button. Restart needs guest software.
Devices can insert or eject an image, toggle saved network adapters,
send Ctrl+Alt+Del and save a guest PNG. Image and link changes update the
machine file. Machine and Settings show the same drive and network controls
between Options and Hardware as Rust. These edits work while the guest is off
or suspended. A changed device or a machine locked by another process
requires reopening the machine before retrying. Disconnected adapters start with the link down before guest
execution. Send clipboard image to guest becomes available when the guest
greets the workstation over EmuPilot Tools and sharing is enabled. Only an
explicit click requests an image from the Mac pasteboard. Files browses guest folders
through EmuPilot Tools. On non-Windows guests it falls back to the QEMU guest
agent, which runs file operations with system privileges. A transfer stays on
its selected connection. Sending from Devices chooses available names on the
guest Desktop. Sending from Files can overwrite files in the selected guest
folder. Save as requires a new host filename. The preview transfers regular
files only. Recursive folders and automatic host clipboard monitoring are pending.
Snapshots can take, rename and restore points on local disks, including
firmware variables and guest memory when QEMU permits migration. The preview
uses QEMU file migration. Restore discards later changes and can power off
a running guest. Delete works while running, paused or powered off. The
guest pauses briefly when switching the active disk after a live merge.
If a merge stops partway through, retry Delete to finish it. If QEMU
cannot confirm a disk switch, the workstation requests a guest stop to
keep writes off the uncertain chain. Reopen the machine and verify the
selected point before continuing.
Suspend saves a running or paused guest to a private `.vmss` file and
closes QEMU. Resume starts a new process and removes the private file
after the guest starts. Shared snapshot memory stays available. Suspend
refuses to overwrite an existing file. Keep the machine and its disks
together and use the same QEMU build and accelerator when resuming memory.

Edit → Virtual Network Editor configures separate private /24 subnets for
NAT and host-only networking. The first DHCP host must be between 4 and 239.
Apply saves the settings for the next power-on. Enter comma-separated LAN
names to make them available under Saved segments when creating a machine.

Saved NAT adapters support TCP and UDP forwarding. An omitted host address binds
to loopback. Review saved forwards before starting a guest. Host-only adapters
use restricted networking. Bridged adapters need a preconfigured TAP interface.
Named LAN segments connect Blood guests on the same host through a private
per-user switch. Segment names ignore case. The switch exits after one minute
without guests. Rust and Blood use separate socket directories. On QEMU 8.x
and 9.0–9.1, Blood uses `reconnect=1` at launch for the same one-second
retry as `reconnect-ms=1000` in the Rust plan.

Use Ctrl+G to capture input and Ctrl+Alt to release it. Preferences → Input
controls automatic capture on click, key press and hover. Hover capture
requires an absolute pointer and ends when the pointer leaves the image
with no buttons down. The workstation uses scan codes for supported keys
after QEMU advertises extended key events. Committed text uses RFB symbols.
Command+C, X and V send the corresponding Control shortcuts to a captured
guest. A paste requests host text only for the visible machine with clipboard
sharing enabled and a connected Tools service. The keyboard shortcut still
works with the guest's own clipboard when sharing is off. Blood waits for
Tools to send the text before pressing V. Tools has no acknowledgement
that the guest applied it. The workstation accepts guest text and PNG images only
while the window is focused and that guest is visible, captured and sharing.
It discards other updates. The Mac helper decodes a bounded PNG without
ancillary metadata and waits for the workstation to recheck focus, capture
and the guest connection before writing to the pasteboard. The maximum
image dimensions are 16,384 pixels per edge and 16,777,216 total pixels.

The keyboard queue spaces key events by at least 10 ms. Ctrl+Alt+Insert sends Ctrl+Alt+Delete to the guest.
Ctrl+Alt+Left and Ctrl+Alt+Right switch tabs. Ctrl+M opens snapshots when
the host has keyboard control.

The visible display asks QEMU to keep scanning every 500 ms while idle
and every 30 ms for 180 ms after a change, subject to UI tick timing.
Hidden sessions wait two seconds between completed updates. Large replies
continue draining across ticks. An instrumented macOS run received a Caps Lock
LED change from a disposable x86 QEMU guest. Synchronizing the host and guest lock keys remains open.

Preferences also controls what happens when
you close a tab or quit while guests are running. Ask me is the default.
Run in Background keeps the workstation process responsible for QEMU.
Power Off stops the affected guests without asking and loses unsaved work.
A failed snapshot or revert cancels the pending close and displays the error. There is no recovery after losing that process.
Do not run the same VM simultaneously in Rust and Blood. Serial ports and
custom arguments are unsupported. Guest tools, AutoProtect and hardware editing
are incomplete. Only use a disposable copy with networking disabled for boot tests.
On a Mac with Metal, run `python3 experimental/check-window.py` after the build
to check native renders, restart behavior and preference isolation. The preview checks the
toolbar, right Machines pane, bottom tabs, status strip, Home cards and visible Alpine Create controls against
Rust desktop measurements. Blood renders at 1180×780 and 680×460. The centered
600-point cards clip at the minimum width in both builds. Preserve Rust’s
layout on each platform. Use the crimson palette, pulse drop in the Home
control, native title and existing status area for experimental branding.
The geometry checks also sample the toolbar, drop, pulse and status label at
both workstation sizes.

On Linux with Docker and QEMU, run
`EMUPILOT_CHECK_LINUX_WINDOW=1 bash experimental/pre-pr.sh origin/develop --require-qemu`.
Linux CI enables this check on x64 and ARM64. A disposable Debian container
verifies the Blood compiler identity against the benchmark build and resolves
the latest wgpu-native release with its SHA-256 digest. It runs the same
headless geometry, library and restart checks using Vulkan and FreeType.
The private pasteboard check is macOS only. Interactive desktop behavior
and hardware acceleration need separate testing.

Linux file dialogs use GTK 3 from the system `/usr/bin/python3` with PyGObject
(Debian packages `python3-gi` and `gir1.2-gtk-3.0`). They require a desktop
session. The workstation passes suggested names, starting folders and filters
as arguments. Canceling returns an empty selection. A missing GTK installation
or failed dialog reports a chooser error. Linux archives currently
contain the command-line tools only. Run `./blood-bench` without arguments for
the build identity. Terminal comparisons respect `NO_COLOR`.

From a checkout with stable Rust, curl and Python 3.12 or newer, run
`bash experimental/build.sh` from the repository root. Every build resolves the
latest published [Blood](https://blood-lang.org/) release and verifies the host
archive against GitHub's SHA-256 digest. Each build checks the latest release
before consulting `target/blood-archives`. It verifies the exact copy it will
extract and downloads a fresh archive if the cached bytes differ. An unavailable
release lookup fails the build. There is no older compiler fallback.
The version and digest in `toolchains.txt` identify the run. Daily CI checks
catch upstream changes between PRs. Advice, warnings, errors, unexpected output
and unrecognized diagnostic formats fail the Blood checks. On macOS with SDK 27.2,
use `SDKROOT=/Library/Developer/CommandLineTools/SDKs/MacOSX26.5.sdk` if installed.
Output goes to `target/experimental`. The isolated Rust harness uses the application
crates and starts from the workspace lockfile. The Blood program runs independently.

Both binaries read stdin. The modes are `encode` and `decode` for Base64, `keys`
for newline-separated key names and chords, `type` for US keyboard text, `settings` for BIOS and UEFI template selection, and
`workspace` for shared home screen data. Comparisons check stdout and stderr,
including malformed cases. Key codes use bit 8 for extended keys or shifted text.
Keyboard error strings are normalized to `invalid` for comparison.

The `model` mode compares VM names, ASCII filenames, single-file paths and
unicast MAC addresses against Rust. The problems mode reads VM JSON from stdin
and compares startup checks for CPU, memory, firmware, storage, device IDs,
network adapters and board options. It does not implement the full saved VM schema.

The `cloud` mode compares the names and sizes of the 13 available installed images.
On POSIX, `compare.py` uses isolated curl fixtures to exercise `cloud-cache`
for every image, including offline use, corrupt replacements, range retries
and cache reuse. With qemu-img, `cloud-install` and `cloud-packed` compare Alpine ARM64 and
Debian x64 configurations, disk size and integrity, and the contents of
the CIDATA volumes. These checks do not download or boot real operating systems.
Running these modes directly with a guest ID on stdin contacts the distribution.
Run them only in a disposable workspace. The installation fixture uses a known
test account and must stay isolated from networks.
The `catalog`, `media` and `hardware` modes compare guest defaults, label detection,
filename suggestions, USB ports and automatic display selection. The `iso` mode
lists files from the requested directory in a `media.iso` fixture. The reader uses
sector reads and applies the Rust limit of 256 MiB per extent.

The library comparison covers discovery depth, mixed extensions, hidden files and
directory symlinks, multiline names and raw Linux filename bytes. The creation comparison writes diskless configurations in
disposable directories for every guest. Rust loads the Blood files. The runner
compares the JSON fields after validating and removing generated UUIDs and MAC
addresses. With QEMU present, the comparison also creates each recommended
sparse QCOW2 disk, verifies its format, integrity and virtual size, and checks
the setup image bytes. The draft and packed cases compare customized settings
and check occupied folders and partial disk cleanup. Rust opens the Blood
packed base and serves it to QEMU for zero reads at both ends of the overlay.
Blood checks the base before writing its overlay. The comparison suite
checks both header generations, interrupted writes, sparse indexes and
duplicate records against Rust. Blood verifies block checksums and the Brotli
window before decoding with macOS Compression or Linux libbrotlidec
(install libbrotli-dev on Debian or Ubuntu). Block tests compare exact bytes
and invalid streams. Blood serves each packed base over its own private read-only
NBD socket for export and VM launch. It validates the local QCOW2 chain
and passes the socket to QEMU without changing any backing filenames. QEMU converts the overlay and
the suite checks the resulting QCOW2, VMDK and OVF capacity against a
resized fixture with guest writes. Launch tests exercise direct overlays and two successive
snapshots, startup failures and a damaged base. The helper negotiates simple and structured replies, including allocation
extents and first-extent queries. Offline snapshot deletion gives QEMU a private helper for up to two
simultaneous reads of the compressed base while it merges QCOW2 layers.
The comparison checks guest bytes after commit, branching, restore and
retry after an interrupted merge. For running or paused guests, Blood
identifies QEMU’s outer QCOW2 layer and checks the private NBD node before
streaming onto a compressed base. Tests verify power state and restored data. General multi-client serving and folding
writes into the compressed base remain open.

**Compress** and **Decompress** operate on a powered-off machine with no
snapshots. Standalone QCOW2, raw, IMG, VDI, VHDX and single-file sparse
VMDK disks can be compressed. External absolute paths and shared raw sources
are copied and retained. Decompression produces a local QCOW2 disk.
The converter needs space for a temporary raw file and the replacement.
Interrupted local QCOW2 conversions are reconciled at start when the backing
file can be identified unambiguously. An interruption can leave a private
backup directory or an unused base.

After power-off and snapshot deletion the desktop queues compressed overlays
of at least 4 MiB for background storage. Blood rebuilds the full base from
the merged guest view and preserves its backing address. It flushes the
directory before replacing the dirty overlay. Rust can fold only the changed
blocks, so temporary space and timing can differ. Unsupported directory
flushes stop the operation. Physical power loss remains untested.

A full clone converts the source to a temporary sparse raw file in the new
folder and writes a fresh compressed base. This requires room for the temporary
file as well as the clone. Blood verifies each encoded block before storing it
and falls back to raw bytes when needed. macOS uses Compression and Linux
uses libbrotlienc. Rust then reads the test clone with its original base hidden
and QEMU compares all guest bytes. Run
creation modes only in private, empty temporary folders.

The storage comparison exercises existing files inside and outside the VM
folder, standalone raw and QCOW2 imports, expansion without shrinking, rejection
of dependent images and collisions. It checks guest data with QEMU and verifies
that the inputs stay unchanged. The preallocation check probes the host first.
If QEMU rejects falloc, the report distinguishes cleanup from successful allocation.
Use only trusted standalone images. The new-machine storage helper treats non-QCOW2
`.raw` and `.img` inputs as raw data. Other disk formats, multipart images,
external data files and packed storage still need separate support.

Install QEMU including `qemu-img` and `qemu-io`, then pass `--require-qemu` to include mandatory live comparisons.
The diskless comparisons check TCG, WHPX and the host platform's hardware
accelerator arguments for each profile. They do not exercise a hypervisor.
Temporary QEMU substitutes check Unix audio driver selection and caching.
The runner uses temporary directories for `disk`, `vm-arm64` and `vm-x64`.
Without that flag, missing tools are reported as skipped. CI requires all three.
The Rust reference uses its Unix socket monitor. Blood uses QMP over child
process pipes. The saved-machine check uses Rust-created configurations with
temporary disks, exercises duplicate launch rejection, display, input, pause,
reset and resume, and checks disk integrity. It injects failed QMP handshakes
and a missing display to check child cleanup. Windows XP uses BIOS. Alpine
profiles run when the corresponding EDK2 firmware is available. These tests
do not install a guest OS.

The runner warms up both binaries, alternates order and reports median elapsed
milliseconds over five samples. Pass `--samples 10` to change this. Times include
process startup, pipes and serialization. They do not measure VM performance.

## Before every PR

Fetch the target branch, then run `bash experimental/pre-pr.sh origin/develop`
(substitute the actual target). Read `target/experimental/GAPS.md` before
opening the PR. Report affected behavior, unmapped files, comparison results
and platform limitations to Steven first. Include the findings in the PR.
Expand each crate in the report to see which unmapped files have a partial
check, what the check covers, and which files have no recorded comparison.
The report identifies the target tip and merge base separately. When the
target has moved ahead, review the listed upstream changes and rerun the
comparisons after integrating them. Results apply to the tested working tree.
For a quick inventory without building, run `python3 experimental/gaps.py`.
A branch push runs the comparison against develop. A PR uses its own base.
Each CI host publishes its own gap analysis in the job summary.

## Keep the port current

1. For every Rust change, run `python3 experimental/parity.py`. It identifies
   changed crates and mapped files, including build and dependency inputs. Untracked, non-ignored files are included.
2. Port changed behavior in the same PR. Add representative success and error cases
   to `compare.py`. Register new source pairs in `PORTS` and update coverage below.
3. Run `bash experimental/build.sh`. After reviewing the changes, run
   `python3 experimental/parity.py --record` and include the reviewed manifest.
   A digest records review only. It cannot establish behavioral equivalence.
4. The benchmark workflow checks the manifest and reruns comparisons on PRs.
   The release workflow attaches separate Linux x64, Linux ARM64 and macOS ARM64 archives with checksums only
   after both the benchmark checks and Rust publication succeed.

## Coverage and remaining work

- Machine Base64, keyboard scan codes, chords, US layout, UEFI variable templates and workspace home data
  have differential tests. No claim of exhaustive input equivalence.
- The 41 guest profiles, ISO directory lookup, QCOW2 creation, resize, overlays,
  conversion, rebase and diskless QEMU state transitions have comparison cases.
- Ordered TCG arguments are compared for every diskless and populated default
  profile, including firmware, boot order, network, sound and guest channels.
  The test checks each monitor transport separately. Blood starts paused and
  continues after its display connects.
- Local socket tests compare Tools shutdown and reboot frames byte for byte
  and compare QEMU guest-agent commands with Rust. They exercise stale,
  fragmented, malformed, refused and timed-out replies. Blood keeps the
  synchronized connection for the final request. Rust reconnects after ping.
  An isolated Alpine ARM64 VM with the QEMU agent provisioned separately
  rebooted and powered down from an instrumented macOS workstation.
  A separate persistent Tools test compares the greeting, clock sync,
  UTF-8 text, image payload and restart against Rust. It exercises partial frames,
  simultaneous 2 MiB sends and receives, and malformed greetings. The native
  test uses isolated PNG, TIFF and empty pasteboards. In a separate
  instrumented run a network-isolated Alpine ARM64 fixture opened the
  Tools port, exchanged greetings, verified the SHA-256 digest of the PNG
  from a private pasteboard and powered off. The Windows EmuPilot Tools
  service remains unverified.
- The file tests compare path joining, filename validation and collision
  handling against Rust. Nine simulated Tools sessions check legacy Desktop
  lookup, binary transfers, empty files, timestamp handling, stale answers,
  partial writes, creation conflicts and refusal to replace a host file.
  Rust deserializes and reserializes the message transcripts. This checks
  protocol compatibility. The Rust transfer engine does not run those sessions.
  In a separate run the instrumented macOS workstation opened Files on an
  isolated Alpine ARM64 VM. A Python fixture on its virtio Tools port listed
  the guest Desktop, checked the uploaded 524,544-byte file by SHA-256 and
  returned it. The saved file matched byte for byte. This fixture exercised
  the guest channel independently of the Windows service.
- Eight simulated QEMU guest-agent sessions cover desktop browsing, binary
  uploads and downloads, denied reads, short writes, malformed replies and
  timeout cleanup. The suite compares the Desktop lookup script with Rust
  and checks guest-family routing across all profiles. Release of an open
  guest handle is best effort if the transport breaks. An instrumented Mac
  run transferred a 524,544-byte file both ways through a real QEMU guest
  agent inside a network-isolated Alpine ARM64 VM. The returned file matched
  byte for byte. Delayed picker substitutes exercised workstation polling
  during selection. Interactive native file dialogs remain unverified.
- An instrumented macOS Metal run booted an isolated Alpine ARM64 guest to
  its login prompt. Its cloud-init seed passed the bundled schema. With no
  network, package installation failed and guest tools were unavailable.
- Remaining machine model behavior, storage, display, networking, concurrent QMP and guest protocols
  still need ports. Then port core orchestration, guest tools, MCP and Spaces.
- Windows, macOS, Linux and Android app front ends, integration tests and
  full-system benchmarks remain outstanding. Keep Rust as the only app package.

## Pickup checklist

1. Fetch the current integration branch and run the pre-PR check above with
   `--require-qemu`. Check the toolchain identities, the branch delta and
   skipped cases in the generated report before interpreting any timings.
2. Extend appliance import to multipart images and live progress.
   Verify name collisions and round trips with unknown JSON fields.
3. Verify native chooser, cancellation, resizing and keyboard focus in a
   running window. Verify interactive guest login and implement editing. Verify native close and save failures.
4. Extend launch comparisons to edited hardware and installed guest sessions before measuring
   startup, responsiveness, CPU and memory on each supported platform.
5. Keep platform results separate. A native macOS render and an emulated
   Linux x64 command-line check do not verify Windows, Android or Linux ARM64.
