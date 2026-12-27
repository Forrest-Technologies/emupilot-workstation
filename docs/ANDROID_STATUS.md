# Android: state and checklist

Where the work on pull request #22 stands, for whoever continues it. Delete this file before the merge, or keep only what is still open.

## Done

- [x] Spaces, desktops, `on phone`, rights, agents, the Hardware Inspector and machines in the app
- [x] Agents ask before they change something, in the app and in notifications, and **Take control** stops them
- [x] Agents make, start, see and delete machines
- [x] Used by touch and by an agent on Android 15 in a container, and what that found is fixed
- [x] Clippy and all tests on Windows, on ARM64 Linux, and clippy for the Android target
- [x] The package builds locally, is signed and verified
- [x] Version raised to 0.1.5, because 0.1.4 is released
- [x] `stage.sh` looks for `libslirp.so`, which is its name in the pinned package. The first run of CI failed there.

## Open before the merge

- [ ] Every check of pull request #22 is green, in the runs for the push and for the pull request. The summary of the pull request shows only one of them.
- [ ] Tried on a phone: install, make a space, open a desktop, let an agent in
- [ ] On that phone, what the container does not have: SELinux, wireless debugging and pairing, Shizuku, camera light, vibration, sensors, location, battery
- [ ] An Android version other than 15

A merge to develop publishes a preview of 0.1.5.

## Ideas for later

- [ ] Sound for programs with windows
- [ ] TalkBack support for the app's own window
- [ ] Color emoji, and letters for Chinese, Japanese and Korean
- [ ] Compressed disks of machines that run for days: what the guest writes stays uncompressed until it is powered off, so the file grows. Fold it in while the machine runs, or say so in the app.
- [ ] A tool for agents that compacts a disk. The app has it in the settings of a disk.
