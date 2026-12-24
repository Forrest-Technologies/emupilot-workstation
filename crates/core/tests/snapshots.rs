//! Snapshot trees against real qcow2 files. Each test writes patterns through `qemu-io` and checks that
//! every surviving state still reads back exactly what it held.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use emupilot_core::host::Qemu;
use emupilot_core::image::Images;
use emupilot_core::model::VmConfig;
use emupilot_core::qmp::Qmp;
use emupilot_core::snapshot::{Captured, Snapshots};
use uuid::Uuid;

struct Lab {
    qemu: Qemu,
    folder: PathBuf,
    config: VmConfig,
    live: Option<std::sync::Arc<Qmp>>,
    child: Option<std::process::Child>,
}

const MIB: u64 = 1 << 20;

impl Lab {
    /// `None` when QEMU is not installed, so the suite still passes on a bare machine.
    fn new(name: &str) -> Option<Self> {
        let Ok(qemu) = Qemu::locate(None) else {
            eprintln!("skipped: QEMU is not installed");
            return None;
        };
        let folder = std::env::temp_dir().join(format!("emupilot-snap-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&folder);
        std::fs::create_dir_all(&folder).unwrap();
        let config: VmConfig = serde_json::from_value(serde_json::json!({
            "format": 1, "id": Uuid::new_v4(), "name": "T", "guest": "other-arm64", "arch": "aarch64", "firmware": "uefi",
            "cpu": { "sockets": 1, "cores": 1 }, "memory_mib": 128,
            "disks": [{ "id": "disk0", "file": "T.qcow2", "bus": "nvme" }]
        }))
        .unwrap();
        let lab = Self { qemu, folder, config, live: None, child: None };
        lab.images().create("T.qcow2", 16 * MIB, false).unwrap();
        Some(lab)
    }

    fn images(&self) -> Images<'_> {
        Images { qemu: &self.qemu, folder: &self.folder }
    }

    fn with<R>(&mut self, f: impl FnOnce(&Snapshots, &mut VmConfig) -> R) -> R {
        let mut config = self.config.clone();
        let images = self.images();
        let path = self.folder.join("T.ftvm");
        let save = |c: &VmConfig| c.save(&path);
        let r =
            f(&Snapshots { images: &images, live: self.live.as_deref(), save: &save, progress: &|_| {} }, &mut config);
        self.config = config;
        r
    }

    fn take(&mut self, name: &str) -> Uuid {
        self.with(|s, c| s.take(c, name, "", false, Captured::default()).unwrap())
    }

    fn go_to(&mut self, id: Uuid) {
        self.with(|s, c| s.go_to(c, id, None).unwrap());
    }

    fn delete(&mut self, id: Uuid) {
        self.with(|s, c| s.delete(c, id).unwrap());
    }

    fn write(&self, mib: u64, pattern: u8) {
        let command = format!("write -P {pattern} {mib}M 1M");
        match &self.live {
            Some(qmp) => {
                let line = format!("qemu-io disk0 \"{command}\"");
                // Its output goes to QEMU's stdout; the reads after power off prove the write landed.
                qmp.execute("human-monitor-command", serde_json::json!({ "command-line": line })).unwrap();
            }
            None => self.qemu_io(&self.config.disks[0].file, &command),
        }
    }

    fn qemu_io(&self, file: &str, command: &str) {
        let out = Command::new(self.qemu.dir.join("qemu-io.exe"))
            .args(["-f", "qcow2", "-c", command, file])
            .current_dir(&self.folder)
            .output()
            .unwrap();
        let text = String::from_utf8_lossy(&out.stdout).into_owned() + &String::from_utf8_lossy(&out.stderr);
        assert!(
            out.status.success() && !text.contains("failed") && !text.contains("error"),
            "{file}: {command}: {text}"
        );
    }

    /// First bytes of successive megabytes.
    fn check(&self, file: &str, expected: &[u8]) {
        for (mib, pattern) in expected.iter().enumerate() {
            self.qemu_io(file, &format!("read -P {pattern} {mib}M 1M"));
        }
    }

    fn check_current(&self, expected: &[u8]) {
        self.check(&self.config.disks[0].file, expected);
    }

    fn check_snapshot(&self, id: Uuid, expected: &[u8]) {
        self.check(&self.config.snapshots.get(id).unwrap().disks["disk0"], expected);
    }

    fn disk_files(&self) -> usize {
        let is_disk = |p: &Path| p.extension().is_some_and(|e| e == "qcow2");
        std::fs::read_dir(&self.folder).unwrap().filter(|e| is_disk(&e.as_ref().unwrap().path())).count()
    }

    fn power_on(&mut self) {
        let socket = self.folder.join("q");
        let _ = std::fs::remove_file(&socket);
        let args = ["-M", "virt", "-accel", "tcg", "-nodefaults", "-display", "none", "-S", "-m", "128"];
        let child = Command::new(self.qemu.dir.join("qemu-system-aarch64.exe"))
            .args(args)
            .args(["-drive", &format!("if=none,id=disk0,format=qcow2,file={}", self.config.disks[0].file)])
            .args(["-device", "nvme,drive=disk0,serial=a"])
            .args(["-qmp", &format!("unix:{},server=on,wait=off", socket.to_string_lossy().replace('\\', "/"))])
            .current_dir(&self.folder)
            .spawn()
            .unwrap();
        self.child = Some(child);
        self.live = Some(Qmp::connect_retry(&socket, Duration::from_secs(20), || true, |_| {}).unwrap());
    }

    fn power_off(&mut self) {
        let _ = self.live.take().unwrap().execute("quit", serde_json::Value::Null);
        self.child.take().unwrap().wait().unwrap();
    }
}

impl Drop for Lab {
    fn drop(&mut self) {
        if let Some(mut child) = self.child.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
        let _ = std::fs::remove_dir_all(&self.folder);
    }
}

#[test]
fn going_back_discards_the_present_and_can_branch() {
    let Some(mut lab) = Lab::new("branch") else { return };
    lab.write(0, 1);
    let a = lab.take("A");
    lab.write(1, 2);
    let b = lab.take("B");
    lab.write(0, 9);
    lab.go_to(a);
    lab.check_current(&[1, 0]);
    assert_eq!(lab.config.snapshots.current, Some(a));
    lab.write(1, 3);
    let c = lab.take("C");
    assert_eq!(lab.config.snapshots.get(c).unwrap().parent, Some(a));
    lab.go_to(b);
    lab.check_current(&[1, 2]);
    lab.go_to(c);
    lab.check_current(&[1, 3]);
    // Three frozen files and one current overlay; abandoned overlays are gone.
    assert_eq!(lab.disk_files(), 4);
}

#[test]
fn deleting_keeps_every_other_state_intact() {
    let Some(mut lab) = Lab::new("delete") else { return };
    lab.write(0, 1);
    let a = lab.take("A");
    lab.write(1, 2);
    let b = lab.take("B");
    lab.write(2, 3);
    let c = lab.take("C");
    lab.write(0, 7);

    // Middle of a chain, one child.
    lab.delete(b);
    lab.check_snapshot(a, &[1, 0, 0]);
    lab.check_snapshot(c, &[1, 2, 3]);
    lab.check_current(&[7, 2, 3]);
    assert_eq!(lab.config.snapshots.get(c).unwrap().parent, Some(a));

    // Give A a second child, then delete A: the files of both branches must survive.
    lab.go_to(a);
    lab.write(1, 5);
    let d = lab.take("D");
    lab.delete(a);
    lab.check_snapshot(c, &[1, 2, 3]);
    lab.check_snapshot(d, &[1, 5, 0]);
    lab.check_current(&[1, 5, 0]);

    // Down to nothing: a single file remains.
    lab.delete(d);
    lab.check_current(&[1, 5, 0]);
    lab.go_to(c);
    lab.delete(c);
    lab.check_current(&[1, 2, 3]);
    assert!(lab.config.snapshots.is_empty());
    assert_eq!(lab.disk_files(), 1);
}

#[test]
fn works_on_a_running_machine() {
    let Some(mut lab) = Lab::new("live") else { return };
    lab.write(0, 1);
    lab.power_on();
    let a = lab.take("A");
    lab.write(1, 2);
    let b = lab.take("B");
    lab.write(2, 3);
    let c = lab.take("C");
    lab.write(0, 8);

    lab.delete(b); // intermediate commit
    lab.delete(c); // commit of the active layer
    lab.write(3, 4);
    lab.power_off();
    lab.check_snapshot(a, &[1, 0, 0, 0]);
    lab.check_current(&[8, 2, 3, 4]);
    assert_eq!(lab.disk_files(), 2);

    // Two children, one of them running: the live one is streamed, the other rebased.
    let d = lab.take("D");
    lab.go_to(a);
    lab.power_on();
    lab.write(1, 6);
    lab.delete(a);
    lab.power_off();
    lab.check_current(&[1, 6, 0, 0]);
    lab.check_snapshot(d, &[8, 2, 3, 4]);
}

#[test]
fn a_disk_added_later_is_detached_but_not_destroyed() {
    let Some(mut lab) = Lab::new("added") else { return };
    let a = lab.take("A");
    lab.images().create("Extra.qcow2", MIB, false).unwrap();
    let mut extra = lab.config.disks[0].clone();
    (extra.id, extra.file) = ("disk1".into(), "Extra.qcow2".into());
    lab.config.disks.push(extra);
    lab.go_to(a);
    assert_eq!(lab.config.disks.len(), 1);
    assert!(lab.folder.join("Extra.qcow2").exists());
}

#[test]
fn a_moved_folder_still_opens() {
    let Some(mut lab) = Lab::new("move") else { return };
    lab.write(0, 1);
    lab.take("A");
    lab.write(1, 2);
    let moved = lab.folder.with_extension("moved");
    let _ = std::fs::remove_dir_all(&moved);
    std::fs::rename(&lab.folder, &moved).unwrap();
    lab.folder = moved;
    lab.check_current(&[1, 2]);
}

#[test]
fn snapshots_with_linked_clones_are_protected() {
    let Some(mut lab) = Lab::new("clones") else { return };
    let a = lab.take("A");
    let clone = lab.folder.join("clone.ftvm");
    std::fs::write(&clone, "").unwrap();
    lab.config.snapshots.items[0].clones.push(clone.clone());
    let error = lab.with(|s, c| s.delete(c, a)).unwrap_err().to_string();
    assert!(error.contains("linked clone 'clone'"), "{error}");
    std::fs::remove_file(clone).unwrap();
    lab.delete(a);
}
