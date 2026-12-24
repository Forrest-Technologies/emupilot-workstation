use crate::host::Machine;
use android_activity::AndroidApp;
use anyhow::{Context, Result, ensure};
use jni::{
    JavaVM,
    objects::{JObject, JValue},
};
use std::{
    fs::{self, File},
    io::{Read, Write},
    os::fd::FromRawFd,
    path::PathBuf,
};
use uuid::Uuid;

#[derive(Default)]
pub struct Library {
    pub dir: PathBuf,
    pub machines: Vec<Machine>,
    pub index: usize,
    pub incoming: Option<File>,
    pub import_x64: bool,
    pub failure: String,
}
impl Library {
    pub fn open(app: &AndroidApp) -> Result<Self> {
        let dir = app.internal_data_path().context("No private storage")?.join("preview-1");
        fs::create_dir_all(&dir)?;
        let path = dir.join("library.json");
        let machines: Vec<Machine> =
            if path.exists() { serde_json::from_slice(&fs::read(path)?)? } else { vec![Machine::new(0)] };
        ensure!(!machines.is_empty(), "Library has no entries");
        let (incoming, failure) = match shared_file(app) {
            Ok(f) => (f, String::new()),
            Err(e) => (None, format!("{e:#}")),
        };
        Ok(Self { dir, machines, index: 0, incoming, failure, import_x64: false })
    }
    pub fn checkpoints(&self) -> Vec<emupilot_core::snapshot::Snapshot> {
        emupilot_core::model::VmConfig::load(&self.selected().path(&self.dir))
            .map(|vm| vm.snapshots.items)
            .unwrap_or_default()
    }
    pub fn selected(&self) -> &Machine {
        &self.machines[self.index]
    }
    pub fn save(&mut self) {
        let result = serde_json::to_vec_pretty(&self.machines)
            .map_err(anyhow::Error::from)
            .and_then(|b| emupilot_machine::model::write_atomic(&self.dir.join("library.json"), &b));
        if let Err(e) = result {
            self.failure = e.to_string();
        }
    }
    pub fn add(&mut self, media: Option<Uuid>) {
        let mut m = Machine::new(self.machines.len());
        if let Some(id) = media {
            m.media = Some(id);
            m.boot = 1;
            m.x64 = self.import_x64;
            m.name = format!("{} ISO {:02}", if m.x64 { "x86_64" } else { "ARM64" }, self.machines.len());
        }
        self.index = self.machines.len();
        self.machines.push(m);
        self.save();
    }
    pub fn change(&mut self, s: &str) {
        let n = self.machines.len();
        match s {
            "Next" => self.index = (self.index + 1) % n,
            "Previous" => self.index = (self.index + n - 1) % n,
            "+ New" => self.add(None),
            _ => {
                let m = &mut self.machines[self.index];
                if m.frozen(&self.dir) {
                    return;
                }
                match s {
                    "CPU" => {
                        m.cpus = match m.cpus {
                            1 => 2,
                            2 => 4,
                            4 => 6,
                            _ => 1,
                        }
                    }
                    "Memory" => {
                        m.ram = match m.ram {
                            512 => 1024,
                            1024 => 2048,
                            2048 => 4096,
                            _ => 512,
                        }
                    }
                    "Network" => m.network = !m.network,
                    "Disk" if !self.dir.join(m.disk()).exists() => {
                        m.gib = match m.gib {
                            2 => 8,
                            8 => 16,
                            16 => 32,
                            32 => 64,
                            _ => 2,
                        }
                    }
                    "Boot" if m.x64 => {
                        (m.bios, m.boot) = match (m.bios, m.boot) {
                            (false, 1) => (false, 2),
                            (false, 2) => (true, 1),
                            (true, 1) => (true, 2),
                            _ => (false, 1),
                        };
                    }
                    "Boot" => m.boot = if m.boot == 2 { if m.media.is_some() { 1 } else { 0 } } else { m.boot + 1 },
                    _ => return,
                }
                self.save();
            }
        }
    }
}
fn shared_file(app: &AndroidApp) -> Result<Option<File>> {
    // Accept a read grant from the Android share sheet. Never resolve a supplied filesystem path.
    let vm = unsafe { JavaVM::from_raw(app.vm_as_ptr().cast())? };
    let mut e = vm.attach_current_thread()?;
    let activity = unsafe { JObject::from_raw(app.activity_as_ptr().cast()) };
    let intent = e.call_method(&activity, "getIntent", "()Landroid/content/Intent;", &[])?.l()?;
    let action = e.call_method(&intent, "getAction", "()Ljava/lang/String;", &[])?.l()?;
    if action.is_null() || e.get_string(&action.into())?.to_str()? != "android.intent.action.SEND" {
        return Ok(None);
    }
    let key = e.new_string("android.intent.extra.STREAM")?;
    let uri = e
        .call_method(
            intent,
            "getParcelableExtra",
            "(Ljava/lang/String;)Landroid/os/Parcelable;",
            &[JValue::Object(&key)],
        )?
        .l()?;
    ensure!(e.is_instance_of(&uri, "android/net/Uri")? && !uri.is_null(), "Share a single ISO");
    let scheme = e.call_method(&uri, "getScheme", "()Ljava/lang/String;", &[])?.l()?;
    ensure!(!scheme.is_null() && e.get_string(&scheme.into())?.to_str()? == "content", "Use a content provider");
    let resolver = e.call_method(&activity, "getContentResolver", "()Landroid/content/ContentResolver;", &[])?.l()?;
    let mode = e.new_string("r")?;
    let fd = e
        .call_method(
            resolver,
            "openFileDescriptor",
            "(Landroid/net/Uri;Ljava/lang/String;)Landroid/os/ParcelFileDescriptor;",
            &[JValue::Object(&uri), JValue::Object(&mode)],
        )?
        .l()?;
    let raw = e.call_method(fd, "detachFd", "()I", &[])?.i()?;
    ensure!(raw >= 0, "Cannot read the shared file");
    // detachFd transfers ownership to Rust.
    Ok(Some(unsafe { File::from_raw_fd(raw) }))
}
pub fn import(mut file: File, dir: PathBuf) -> Result<Uuid> {
    let id = Uuid::new_v4();
    let partial = dir.join(format!("{id}.partial"));
    let mut header = vec![0; 65536];
    file.read_exact(&mut header)?;
    let mut descriptors = header[32768..].as_chunks::<2048>().0.iter().map(|s| &s[1..6]);
    ensure!(descriptors.any(|id| matches!(id, b"CD001" | b"NSR02" | b"NSR03")), "Expected an ISO 9660 or UDF image");
    let copy = || -> Result<()> {
        let mut out = File::create_new(&partial)?;
        out.write_all(&header)?;
        std::io::copy(&mut file, &mut out)?;
        out.sync_all()?;
        fs::rename(&partial, dir.join(format!("{id}.iso")))?;
        Ok(())
    };
    let mut copy = copy;
    if let Err(e) = copy() {
        let _ = fs::remove_file(partial);
        return Err(e);
    }
    Ok(id)
}
