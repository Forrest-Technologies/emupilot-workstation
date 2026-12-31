//! Snapshot trees built from qcow2 overlays.
//!
//! Taking a snapshot freezes every disk file and continues in a new overlay on top of it
//! (`Name-000001.qcow2`), so a snapshot can have any number of children and can back linked clones.
//!
//! Invariants:
//! * A file referenced by a snapshot is never written, except to merge a child while that snapshot is
//!   being deleted.
//! * Images are changed before the configuration that refers to them, and files are removed after it, so
//!   an interruption at any point leaves a configuration that opens. At worst an unused file remains.
//! * A snapshot being deleted is marked first; once merging starts its contents are no longer valid, and
//!   deleting it again finishes the job.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use time::OffsetDateTime;
use uuid::Uuid;

use crate::host::as_printed;
use crate::image::Images;
use crate::model::{SavedState, VmConfig, file_stem_for};
use crate::qmp::Qmp;

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct SnapshotTree {
    /// Snapshot the current state descends from.
    #[serde(default)]
    pub current: Option<Uuid>,
    #[serde(default)]
    pub items: Vec<Snapshot>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Snapshot {
    pub id: Uuid,
    pub name: String,
    #[serde(default)]
    pub description: String,
    #[serde(with = "time::serde::rfc3339")]
    pub created: OffsetDateTime,
    #[serde(default)]
    pub parent: Option<Uuid>,
    /// Taken by AutoProtect.
    #[serde(default)]
    pub auto: bool,
    /// Disk id to frozen file.
    pub disks: BTreeMap<String, String>,
    #[serde(default)]
    pub nvram: Option<String>,
    /// Memory image, when the VM was running and its accelerator can save state.
    #[serde(default)]
    pub memory: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub accelerator: Option<String>,
    /// Configuration files of linked clones that depend on this snapshot.
    #[serde(default)]
    pub clones: Vec<PathBuf>,
    #[serde(default)]
    pub deleting: bool,
    pub config: Box<VmConfig>,
}

impl SnapshotTree {
    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    pub fn get(&self, id: Uuid) -> Result<&Snapshot> {
        self.items.iter().find(|s| s.id == id).ok_or_else(|| anyhow!("The snapshot no longer exists."))
    }

    fn get_mut(&mut self, id: Uuid) -> Result<&mut Snapshot> {
        self.items.iter_mut().find(|s| s.id == id).ok_or_else(|| anyhow!("The snapshot no longer exists."))
    }

    pub fn children(&self, parent: Option<Uuid>) -> impl Iterator<Item = &Snapshot> {
        self.items.iter().filter(move |s| s.parent == parent)
    }

    pub fn suggest_name(&self) -> String {
        (self.items.len() + 1..)
            .map(|n| format!("Snapshot {n}"))
            .find(|name| self.items.iter().all(|s| &s.name != name))
            .unwrap()
    }
}

/// What the caller captured from a running machine.
#[derive(Default)]
pub struct Captured {
    pub accelerator: Option<String>,
    pub nvram: Option<String>,
    pub memory: Option<String>,
}

pub struct Snapshots<'a> {
    pub images: &'a Images<'a>,
    /// Monitor of the VM when it is running.
    pub live: Option<&'a Qmp>,
    /// Persists the configuration.
    pub save: &'a dyn Fn(&VmConfig) -> Result<()>,
    pub progress: &'a dyn Fn(f32),
}

impl Snapshots<'_> {
    fn exists(&self, file: &str) -> bool {
        self.images.folder.join(file).exists()
    }

    fn remove(&self, file: &str) {
        let _ = std::fs::remove_file(self.images.folder.join(file));
    }

    /// `Disk.qcow2` and `Disk-000004.qcow2` both continue as `Disk-00000N.qcow2` with the next free N.
    fn overlay_name(&self, file: &str, taken: &[String]) -> String {
        let stem = Path::new(file).file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
        let base = match stem.rsplit_once('-') {
            Some((base, n)) if n.len() == 6 && n.bytes().all(|b| b.is_ascii_digit()) => base,
            _ => &stem,
        };
        let base = file_stem_for(base);
        (1..).map(|n| format!("{base}-{n:06}.qcow2")).find(|name| !self.exists(name) && !taken.contains(name)).unwrap()
    }

    pub fn take(
        &self,
        config: &mut VmConfig,
        name: &str,
        description: &str,
        auto: bool,
        captured: Captured,
    ) -> Result<Uuid> {
        if name.trim().is_empty() {
            bail!("Enter a name for the snapshot.");
        }
        let mut next = config.clone();
        let mut frozen = BTreeMap::new();
        let mut overlays: Vec<String> = Vec::new();
        for disk in next.disks.iter_mut().filter(|d| !d.independent) {
            let overlay = self.overlay_name(&disk.file, &overlays);
            frozen.insert(disk.id.clone(), std::mem::replace(&mut disk.file, overlay.clone()));
            overlays.push(overlay);
        }

        let result = match self.live {
            Some(qmp) if !overlays.is_empty() => {
                let actions: Vec<Value> = next
                    .disks
                    .iter()
                    .filter(|d| !d.independent)
                    .map(|d| {
                        json!({ "type": "blockdev-snapshot-sync",
                                "data": { "device": d.id, "snapshot-file": d.file, "format": "qcow2" } })
                    })
                    .collect();
                qmp.execute("transaction", json!({ "actions": actions })).map(|_| ())
            }
            Some(_) => Ok(()),
            None => frozen.iter().try_for_each(|(id, file)| {
                let disk = next.disks.iter().find(|d| &d.id == id).unwrap();
                self.images.create_overlay(&disk.file, file)
            }),
        };
        if let Err(e) = result {
            overlays.iter().for_each(|f| self.remove(f));
            return Err(e).context("The snapshot could not be taken");
        }

        let id = Uuid::new_v4();
        let mut saved_config = Box::new(config.clone());
        saved_config.snapshots = SnapshotTree::default();
        saved_config.saved_state = None;
        next.snapshots.items.push(Snapshot {
            id,
            name: name.trim().to_owned(),
            description: description.to_owned(),
            created: OffsetDateTime::now_utc(),
            parent: config.snapshots.current,
            auto,
            disks: frozen,
            nvram: captured.nvram,
            memory: captured.memory,
            accelerator: captured.accelerator,
            clones: Vec::new(),
            deleting: false,
            config: saved_config,
        });
        next.snapshots.current = Some(id);
        // A running VM already writes to the overlays, so memory must follow even if saving fails.
        *config = next;
        (self.save)(config)?;
        Ok(id)
    }

    /// Returns the machine to a snapshot. The current state is discarded. The VM must be off.
    pub fn go_to(&self, config: &mut VmConfig, id: Uuid, nvram: Option<&str>) -> Result<()> {
        if self.live.is_some() {
            bail!("The virtual machine must be powered off to return to a snapshot.");
        }
        let snapshot = config.snapshots.get(id)?.clone();
        if snapshot.deleting {
            bail!("'{}' was only partly deleted and can no longer be used. Delete it again to finish.", snapshot.name);
        }
        let mut next = (*snapshot.config).clone();
        next.id = config.id;
        next.name = config.name.clone();
        next.description = config.description.clone();
        next.options.auto_protect = config.options.auto_protect.clone();
        next.snapshots = config.snapshots.clone();
        next.snapshots.current = Some(id);
        next.saved_state = snapshot.memory.clone().map(|file| SavedState {
            file,
            shared: true,
            accelerator: snapshot.accelerator.clone(),
        });

        let mut created: Vec<String> = Vec::new();
        for disk in &mut next.disks {
            let Some(frozen) = snapshot.disks.get(&disk.id) else { continue };
            let overlay = self.overlay_name(frozen, &created);
            if let Err(e) = self.images.create_overlay(&overlay, frozen) {
                created.iter().for_each(|f| self.remove(f));
                return Err(e).with_context(|| format!("'{}' could not be restored", snapshot.name));
            }
            disk.file = overlay.clone();
            created.push(overlay);
        }
        if let (Some(from), Some(to)) = (&snapshot.nvram, nvram) {
            std::fs::copy(self.images.folder.join(from), self.images.folder.join(to))
                .context("restoring the firmware settings")?;
        }

        (self.save)(&next)?;
        let previous = std::mem::replace(config, next);
        self.discard_current(&previous, config, &snapshot);
        Ok(())
    }

    /// Removes files only the abandoned state used. Disks the snapshot knows nothing about were added
    /// later: they are detached, but their files stay.
    fn discard_current(&self, previous: &VmConfig, now: &VmConfig, snapshot: &Snapshot) {
        let referenced = |file: &str| {
            now.disks.iter().any(|d| d.file == file)
                || now.snapshots.items.iter().any(|s| {
                    s.disks.values().any(|f| f == file)
                        || s.config.disks.iter().any(|d| d.independent && d.file == file)
                })
        };
        for disk in previous.disks.iter().filter(|d| snapshot.disks.contains_key(&d.id)) {
            if !referenced(&disk.file) && !Path::new(&disk.file).is_absolute() {
                self.remove(&disk.file);
            }
        }
        if let Some(state) = &previous.saved_state
            && !state.shared
        {
            self.remove(&state.file);
        }
    }

    pub fn delete(&self, config: &mut VmConfig, id: Uuid) -> Result<()> {
        let snapshot = config.snapshots.get(id)?.clone();
        let clones: Vec<_> = snapshot.clones.iter().filter(|c| c.exists()).collect();
        if let Some(clone) = clones.first() {
            bail!(
                "'{}' cannot be deleted because the linked clone '{}' depends on it.",
                snapshot.name,
                clone.file_stem().unwrap_or_default().to_string_lossy()
            );
        }
        if config.saved_state.as_ref().is_some_and(|s| s.shared && Some(&s.file) == snapshot.memory.as_ref()) {
            bail!("'{}' holds the memory of the suspended virtual machine. Resume it first.", snapshot.name);
        }
        config.snapshots.get_mut(id)?.deleting = true;
        (self.save)(config)?;

        let mut obsolete: Vec<String> = Vec::new();
        for (disk, frozen) in &snapshot.disks {
            obsolete.extend(self.release(config, id, disk, frozen)?);
            // Record each disk as it is done, so a retry does not merge it twice.
            config.snapshots.get_mut(id)?.disks.remove(disk);
            (self.save)(config)?;
            obsolete.drain(..).for_each(|f| self.remove(&f));
        }

        for child in config.snapshots.items.iter_mut().filter(|s| s.parent == Some(id)) {
            child.parent = snapshot.parent;
        }
        if config.snapshots.current == Some(id) {
            config.snapshots.current = snapshot.parent;
        }
        config.snapshots.items.retain(|s| s.id != id);
        (self.save)(config)?;
        snapshot.nvram.iter().chain(&snapshot.memory).for_each(|f| self.remove(f));
        Ok(())
    }

    /// Makes `frozen` unnecessary for everything except the snapshot being deleted, and updates `config`
    /// to match. Returns files that can be removed once `config` is saved.
    fn release(&self, config: &mut VmConfig, id: Uuid, disk: &str, frozen: &str) -> Result<Vec<String>> {
        let mut files: BTreeSet<String> =
            config.disks.iter().filter(|d| d.id == disk).map(|d| d.file.clone()).collect();
        files.extend(config.snapshots.items.iter().filter(|s| s.id != id).filter_map(|s| s.disks.get(disk).cloned()));
        if files.contains(frozen) || !self.exists(frozen) {
            return Ok(Vec::new());
        }
        let backing_of = |file: &str| -> Result<Option<String>> { Ok(self.images.info(file)?.backing_filename) };
        let mut children = Vec::new();
        for file in &files {
            if backing_of(file)?.is_some_and(|b| self.same_file(&b, frozen)) {
                children.push(file.clone());
            }
        }

        // The base image of an imported disk may be in a format that cannot take a merge.
        let mergeable = self.images.info(frozen)?.format == "qcow2" && !Path::new(frozen).is_absolute();
        let has_clones = |file: &str| {
            config
                .snapshots
                .items
                .iter()
                .any(|s| s.disks.get(disk).is_some_and(|f| f == file) && s.clones.iter().any(|c| c.exists()))
        };
        if let [child] = children.as_slice()
            && mergeable
            && !has_clones(child)
        {
            // One child: fold it into the frozen file, which then takes its place. Cheap, because only the
            // child's own data moves.
            self.merge_down(config, disk, child, frozen)?;
            for file in &files {
                if file != child && backing_of(file)?.is_some_and(|b| self.same_file(&b, child)) {
                    self.images.repoint(file, frozen)?;
                }
            }
            let rename = |file: &mut String| {
                if file == child {
                    *file = frozen.to_owned();
                }
            };
            config.disks.iter_mut().filter(|d| d.id == disk).for_each(|d| rename(&mut d.file));
            for s in config.snapshots.items.iter_mut().filter(|s| s.id != id) {
                s.disks.get_mut(disk).into_iter().for_each(&rename);
            }
            return Ok(vec![child.clone()]);
        }

        // Several children: each one takes a copy of what it inherits, then nothing needs the file.
        let below = backing_of(frozen)?;
        for child in &children {
            self.lift(child, below.as_deref())?;
        }
        Ok(vec![frozen.to_owned()])
    }

    fn same_file(&self, a: &str, b: &str) -> bool {
        let full = |f: &str| self.images.folder.join(f.replace('/', "\\"));
        full(a).as_os_str().eq_ignore_ascii_case(full(b).as_os_str())
    }

    fn merge_down(&self, config: &VmConfig, disk: &str, child: &str, frozen: &str) -> Result<()> {
        let Some(qmp) = self.live else { return self.images.commit(child, self.progress) };
        let nodes = self.live_nodes(qmp)?;
        let (Some(top), Some(base)) = (self.node_for(&nodes, child), self.node_for(&nodes, frozen)) else {
            return self.images.commit(child, self.progress);
        };
        let active = config.disks.iter().any(|d| d.id == disk && d.file == child);
        let mut args = json!({ "device": disk, "base-node": base, "job-id": "merge", "auto-dismiss": false });
        if !active {
            args["top-node"] = json!(top);
        }
        self.run_job(qmp, "block-commit", args)
    }

    /// Copies the data `child` inherits from its backing file into it and moves it onto `below`.
    fn lift(&self, child: &str, below: Option<&str>) -> Result<()> {
        if let Some(qmp) = self.live {
            let nodes = self.live_nodes(qmp)?;
            if let Some(node) = self.node_for(&nodes, child) {
                let mut args = json!({ "device": node, "job-id": "merge", "auto-dismiss": false });
                if let Some(below) = below {
                    let base = self.node_for(&nodes, below).context("the disk chain changed unexpectedly")?;
                    args["base-node"] = json!(base);
                }
                return self.run_job(qmp, "block-stream", args);
            }
        }
        self.images.rebase(child, below, self.progress)
    }

    /// Node name and file of every image the running VM has open.
    fn live_nodes(&self, qmp: &Qmp) -> Result<Vec<(String, String)>> {
        let nodes = qmp.execute("query-named-block-nodes", json!({ "flat": true }))?;
        let text = |node: &Value, key: &str| node.get(key).and_then(Value::as_str).map(str::to_owned);
        Ok(nodes
            .as_array()
            .into_iter()
            .flatten()
            .filter(|n| !matches!(n.get("drv").and_then(Value::as_str), Some("file" | "nbd")))
            .filter_map(|n| Some((text(n, "node-name")?, text(n, "file")?)))
            .collect())
    }

    fn node_for(&self, nodes: &[(String, String)], file: &str) -> Option<String> {
        let printed = as_printed(file);
        nodes.iter().find(|(_, f)| self.same_file(f, &printed)).map(|(node, _)| node.clone())
    }

    fn run_job(&self, qmp: &Qmp, command: &str, arguments: Value) -> Result<()> {
        qmp.execute(command, arguments)?;
        loop {
            std::thread::sleep(Duration::from_millis(100));
            let jobs = qmp.execute("query-jobs", Value::Null)?;
            let Some(job) = jobs.as_array().and_then(|j| j.iter().find(|j| j["id"] == "merge")) else {
                bail!("QEMU lost track of the merge");
            };
            let number = |key: &str| job.get(key).and_then(Value::as_f64).unwrap_or(0.0);
            if number("total-progress") > 0.0 {
                (self.progress)((number("current-progress") / number("total-progress") * 100.0) as f32);
            }
            match job["status"].as_str() {
                Some("ready") => {
                    qmp.execute("job-complete", json!({ "id": "merge" }))?;
                }
                Some("concluded") => {
                    let error = job.get("error").and_then(Value::as_str).map(str::to_owned);
                    qmp.execute("job-dismiss", json!({ "id": "merge" }))?;
                    return match error {
                        Some(error) => Err(anyhow!("{error}")).context("The snapshot could not be merged"),
                        None => Ok(()),
                    };
                }
                _ => {}
            }
        }
    }
}
