# Security

Use GitHub private vulnerability reporting if available. Otherwise contact the maintainers privately before sharing sensitive details. Keep VM images, logs, credentials, dumps and guest screenshots out of public issues.

- Grant MCP access only to clients you trust. Review machine and folder permissions before opening sensitive guests. Hardware access can expose guest memory and secrets.
- Treat writable shared folders, port forwarding, clipboard synchronization and guest tools as explicit trust boundaries. A snapshot does not roll back changes to external resources.
- Keep QEMU, guest drivers and the guest OS patched. Verify downloads with the publisher. Use an isolated lab for untrusted workloads.
- Unattended installation can write credentials into local setup files. Use disposable credentials and protect VM directories.
- The application stores preferences and runtime data under LocalAppData in EmuPilotWorkstation. Set EMUPILOT_DATA to isolate a test profile. Avoid opening the same writable disk in multiple instances.
