# Initial migration record

## Source and scope

Forrest-Technologies/fortech-virt → Forrest-Technologies/emupilot-workstation. The input was the uncommitted Rust workspace on claude/rust-rewrite, based on 7357194. The source commit alone does not reproduce that snapshot. The destination starts from its own Apache license initializer, 02f10f8. The import excludes the .NET and MAUI projects, original Git history, old desktop artwork, build outputs and test captures.

The six Rust crates retain QEMU orchestration, WHPX and software emulation, display and input, machine creation, import and export, networking, hardware configuration, snapshots, cloning, guest integration and MCP. Existing .ftvm files and the guest wire protocol retain their identifiers. The profile directory and executable names changed. Reopen existing machines explicitly and update MCP client commands. Shut down the previous application before using its disks.

## Design review

A compact command bar changes with the selected session. The library and its resize handle live on the right. Sessions run along the lower edge. The home view prioritizes creation, gives MCP setup and permission review their own controls, and reports host capabilities. Guest views retain a large console with optional panels. The new mark, dark slate surfaces, mint focus and action colors, violet agent actions, and snapshot history layout distinguish the application from the old top-tab, left-library and large-tile composition.

Private before and after captures were taken with the native test harness. Review covered default launch, 900×620 and 1440×900 layouts, creation, configuration, network validation, preferences, agent setup and denial, snapshots, cloning, running and paused consoles, full screen and guest-window integration. Compact layouts drop secondary text first. A small-window overlap and unreadable control labels were corrected. Shared dialog styling also applies to import and progress forms. The command bar includes minimize, maximize, restore and close. Dialogs use flat draggable headers and section labels. Native hit testing preserves edge resizing. Tests cover the resize corner, caption hit zones, maximize and restore, and dismissing an agent prompt with the custom close button. The OS still owns file pickers and certain popup surfaces. No theme selector is shipped.

## Verification and limits

- Windows ARM64, QEMU 11.1.0 and WHPX. Formatting, strict Clippy, locked workspace build and serial tests passed. The regular suite reported 186 passed and 10 ignored. Concurrent QEMU launches initially exceeded available paging capacity. The complete serial run passed all eight engine cases, hardware tests, snapshot integration and MCP integration.
- Five opt-in UI tests passed individually. Alpine Standard 3.25.1 ARM64 was verified against the publisher’s SHA-256 digest. Guest tests exercised boot, keyboard and mouse events, input release, pause, resume, media ejection, snapshots, shutdown and a simulated guest-tools peer. This does not certify installation in a Windows guest.
- The release script produced the ARM64 workstation and ARM64 and x64 guest tools locally. The built workstation completed MCP initialization and listed 26 tools. The x64 workspace passed cargo check. No binaries or guest images are included.
- No light-theme host or x64 runtime was available. The owner accepted recording these gaps. A light-host startup flash check, full accessibility review, cloud provisioning, live Windows guest driver installation and hosted CI remain outstanding. Linux and macOS hosts require platform work.
- See [third-party software](../THIRD_PARTY.md) for origin and licensing. The review addresses visual differentiation and source hygiene. It does not establish legal clearance or trademark availability.
