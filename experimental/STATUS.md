# Blood workstation checkpoint

Development is paused. Rust remains the primary application and the behavior reference. Blood is an independent experimental implementation for benchmarking with disposable machines. Keep its archives out of normal installers, signing, updates and production dependencies.

## Gap report against develop at 2a818a617a18

Of 246 Rust files including tests, 24 have mapped comparisons, 21 have only a documented partial check and 201 have no recorded comparison. A mapping names behavior to compare. It does not certify a whole module. There is no validated completion percentage.

| Area | Evidence at handoff | Remaining work |
|---|---|---|
| Unix workstation | Metal and ARM64 Vulkan headless checks for Home, Create, library and restart. Blood colors, droplet and title use existing space. | Compare every page, menu, shortcut, focus transition, file drop, resize and native display scale against Rust. Check Inspector shortcuts, File export and Seamless navigation first. |
| Machines and storage | Selected QEMU launches, controls, snapshots, cloning, import, export and packed disk operations. The checkpoint adds background disk measurements to machine details. | Test external disks, complex backing chains, startup recovery, compaction, interruption and sustained performance. Check legacy defaults and suspension blockers. |
| Guest integration and MCP | Selected Tools and guest-agent exchanges, permissions, local inventory, settings, log tails and screenshots. | Exercise real guest applications, reconnection, concurrent requests, cancellation, audit logging, remaining tools and transports. |
| Other platforms | Some platform launch arguments compared. | Windows workstation, Android, Spaces, guest Tools and native host integration require independent implementation and validation. |
| Delivery | Rolling stable Rust, latest Blood, diagnostic checks, drift manifest and separate benchmark packaging. | Validate each release host, archive contents, signer and updater isolation. Test actual hardware acceleration per platform. |

The last completed macOS comparison before the disk measurements covered 41 profiles. The Linux ARM64 guest completed the earlier inventory and headless checks at edc9b53. The subsequent Linux run was interrupted. Do not transfer those passes to a newer revision. The PR records the checkpoint run. Hosted CI and release validation remain separate.

Two Rust fixes affect the comparison baseline. Cloud-init omits an empty authorized-key list. Guest serial-port detection stops at the next device. Review both independently of the experimental build.

## Resume checklist

- [ ] Fetch the live target and inspect new Rust changes and the per-file gap inventory.
- [ ] Run the commands below in the dedicated worktree. Review every failure and skip. Record the actual host and toolchains with the results.
- [ ] Finish the Unix interaction gaps above. Preserve tool positions, pane dimensions, spacing, visibility and navigation. Keep Blood branding within existing controls.
- [ ] Close machine, storage, guest and MCP gaps with paired fixtures and real guest tests. Include failure paths and permission changes during requests.
- [ ] Implement and verify the other platform surfaces against their own Rust builds. Keep incomplete comparisons classified as partial.
- [ ] Verify isolated benchmark archives on release hosts. No production rollout is authorized.
- [ ] For every future PR, review drift before updating the manifest. Give Steven the affected behavior, failures, skips, layout differences and release impact before opening the PR.

```sh
git fetch origin develop
python3 -B -W error experimental/gaps.py origin/develop
python3 -B -W error experimental/parity.py
python3 -B -W error -m unittest discover -s experimental -p 'test*.py'
bash experimental/pre-pr.sh origin/develop --require-qemu
```

Read the generated `target/experimental/GAPS.md` for the live inventory and run results. See the [benchmark guide](README.md) for prerequisites, fixtures and platform limits.
