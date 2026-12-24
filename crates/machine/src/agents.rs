//! What AI agents may do. They connect through the control interface in `emupilot-mcp`.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

/// What agents have done with a virtual machine, in its folder.
pub const LOG: &str = "agents.log";
pub const OLD_LOG: &str = "agents-previous.log";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Permission {
    Deny,
    /// The user decides when it comes up.
    #[default]
    Ask,
    Allow,
}

impl Permission {
    pub const ALL: [Permission; 3] = [Permission::Allow, Permission::Ask, Permission::Deny];

    pub fn label(self) -> &'static str {
        match self {
            Permission::Deny => "Do not allow",
            Permission::Ask => "Ask me",
            Permission::Allow => "Allow",
        }
    }
}

/// Something an agent wants to do.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Right {
    /// See and use a virtual machine, and change its settings.
    Operate(Uuid),
    /// Reach below its operating system: processors, memory, devices, firmware.
    Hardware(Uuid),
    Delete(Uuid),
    Create,
    /// Use files of this computer, by the full path of the file or folder.
    Files {
        path: PathBuf,
        write: bool,
    },
}

/// Decisions about one virtual machine. The general ones apply where there is none.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Grant {
    pub operate: Option<Permission>,
    pub hardware: Option<Permission>,
    pub delete: Option<Permission>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Folder {
    pub path: PathBuf,
    #[serde(default)]
    pub write: bool,
}

/// The interface over HTTP, for agents that cannot start a program on this computer.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Http {
    pub enabled: bool,
    pub port: u16,
    pub token: String,
}

impl Default for Http {
    fn default() -> Self {
        Self { enabled: false, port: 7337, token: String::new() }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Agents {
    pub enabled: bool,
    pub operate: Permission,
    pub hardware: Permission,
    pub create: Permission,
    pub delete: Permission,
    pub machines: BTreeMap<Uuid, Grant>,
    pub folders: Vec<Folder>,
    pub http: Http,
}

impl Default for Agents {
    fn default() -> Self {
        Self {
            enabled: true,
            operate: Permission::Ask,
            hardware: Permission::Ask,
            create: Permission::Ask,
            delete: Permission::Ask,
            machines: BTreeMap::new(),
            folders: Vec::new(),
            http: Http::default(),
        }
    }
}

impl Agents {
    pub fn decide(&self, right: &Right) -> Permission {
        let of = |vm: &Uuid, own: fn(&Grant) -> Option<Permission>, general| {
            self.machines.get(vm).and_then(own).unwrap_or(general)
        };
        let operate = |vm: &Uuid| of(vm, |g| g.operate, self.operate);
        if !self.enabled {
            return Permission::Deny;
        }
        match right {
            Right::Operate(vm) => operate(vm),
            // Nobody gets below a system they may not even look at.
            Right::Hardware(vm) if operate(vm) == Permission::Deny => Permission::Deny,
            Right::Hardware(vm) => of(vm, |g| g.hardware, self.hardware),
            Right::Delete(vm) if operate(vm) == Permission::Deny => Permission::Deny,
            Right::Delete(vm) => of(vm, |g| g.delete, self.delete),
            Right::Create => self.create,
            Right::Files { path, write } => {
                let granted = self.folders.iter().any(|f| (f.write || !write) && contains(&f.path, path));
                if granted { Permission::Allow } else { Permission::Ask }
            }
        }
    }

    /// Remembers a decision of the user.
    pub fn remember(&mut self, right: &Right, permission: Permission) {
        match right {
            Right::Operate(vm) => self.machines.entry(*vm).or_default().operate = Some(permission),
            Right::Hardware(vm) => {
                let grant = self.machines.entry(*vm).or_default();
                grant.hardware = Some(permission);
                if permission == Permission::Allow {
                    grant.operate = Some(permission);
                }
            }
            Right::Delete(vm) => self.machines.entry(*vm).or_default().delete = Some(permission),
            Right::Create => self.create = permission,
            Right::Files { path, write } if permission == Permission::Allow => {
                self.folders.retain(|f| !contains(path, &f.path) || (f.write && !write));
                self.folders.push(Folder { path: path.clone(), write: *write });
            }
            Right::Files { .. } => {}
        }
    }

    /// What an agent has made is its own, except for what lies below the operating system.
    pub fn adopt(&mut self, vm: Uuid) {
        let own = Some(Permission::Allow);
        self.machines.insert(vm, Grant { operate: own, hardware: None, delete: own });
    }
}

/// Whether `path` is `folder` or in it. Both are complete, without `..`.
pub fn contains(folder: &Path, path: &Path) -> bool {
    #[cfg(unix)]
    {
        // Compare raw components. Lossy UTF-8 conversion can collapse distinct filenames.
        path.starts_with(folder)
    }
    #[cfg(windows)]
    {
        let words = |p: &Path| -> Vec<String> {
            p.components().map(|c| c.as_os_str().to_string_lossy().to_lowercase()).collect()
        };
        words(path).starts_with(&words(folder))
    }
}

/// Where a path really leads, with all links followed, also if the end of it does not exist yet.
pub fn real_path(path: &str) -> Result<PathBuf> {
    let path = Path::new(path);
    if !path.is_absolute() {
        bail!("'{}' is not a full path on this computer.", path.display());
    }
    if path.components().any(|c| c == std::path::Component::ParentDir) {
        bail!("Name '{}' without '..'.", path.display());
    }
    let mut missing = Vec::new();
    let mut present = path;
    loop {
        match std::fs::canonicalize(present) {
            Ok(real) => {
                let mut real = plain(real);
                real.extend(missing.iter().rev());
                return Ok(real);
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                // A dangling symlink is an existing redirect, never an ordinary missing name.
                match std::fs::symlink_metadata(present) {
                    Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
                    Err(err) => return Err(err.into()),
                    Ok(_) => bail!("Cannot resolve {}", present.display()),
                }
                missing.push(present.file_name().context("This drive or folder does not exist.")?);
                present = present.parent().context("This drive does not exist.")?;
            }
            Err(e) => return Err(e).with_context(|| format!("looking for {}", path.display())),
        }
    }
}

/// Without the `\\?\` that Windows puts in front, which many programs do not understand.
fn plain(path: PathBuf) -> PathBuf {
    let text = path.to_string_lossy();
    match text.strip_prefix(r"\\?\UNC\") {
        Some(rest) => PathBuf::from(format!(r"\\{rest}")),
        None => text.strip_prefix(r"\\?\").map(PathBuf::from).unwrap_or(path),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decisions_about_one_machine_come_first() {
        let (mine, other) = (Uuid::new_v4(), Uuid::new_v4());
        let mut agents = Agents::default();
        assert_eq!(agents.decide(&Right::Operate(mine)), Permission::Ask);
        agents.remember(&Right::Hardware(mine), Permission::Allow);
        assert_eq!(agents.decide(&Right::Operate(mine)), Permission::Allow);
        assert_eq!(agents.decide(&Right::Hardware(mine)), Permission::Allow);
        assert_eq!(agents.decide(&Right::Delete(mine)), Permission::Ask);
        assert_eq!(agents.decide(&Right::Hardware(other)), Permission::Ask);
        agents.remember(&Right::Operate(mine), Permission::Deny);
        assert_eq!(agents.decide(&Right::Hardware(mine)), Permission::Deny);
        agents.adopt(other);
        assert_eq!(agents.decide(&Right::Delete(other)), Permission::Allow);
        assert_eq!(agents.decide(&Right::Hardware(other)), Permission::Ask);
        agents.enabled = false;
        assert_eq!(agents.decide(&Right::Delete(other)), Permission::Deny);
    }

    #[test]
    #[cfg(windows)]
    fn folders_are_granted_with_what_is_in_them() {
        let files = |path: &str, write| Right::Files { path: path.into(), write };
        let mut agents = Agents::default();
        agents.remember(&files(r"C:\Work", false), Permission::Allow);
        assert_eq!(agents.decide(&files(r"c:\work\a\b.txt", false)), Permission::Allow);
        assert_eq!(agents.decide(&files(r"C:\Work\a", true)), Permission::Ask);
        assert_eq!(agents.decide(&files(r"C:\Workshop", false)), Permission::Ask);
        agents.remember(&files(r"C:\Work", true), Permission::Allow);
        assert_eq!(agents.folders.len(), 1);
        assert_eq!(agents.decide(&files(r"C:\Work\a", true)), Permission::Allow);
    }

    #[test]
    #[cfg(unix)]
    fn unix_folder_grants_are_exact() {
        use std::os::unix::ffi::OsStrExt;
        let files = |path: &str, write| Right::Files { path: path.into(), write };
        let mut agents = Agents::default();
        agents.remember(&files("/Work", false), Permission::Allow);
        assert_eq!(agents.decide(&files("/Work/a/b.txt", false)), Permission::Allow);
        for other in ["/work/a", "/Workshop", "/elsewhere"] {
            assert_eq!(agents.decide(&files(other, false)), Permission::Ask);
        }
        assert_eq!(agents.decide(&files("/Work/a", true)), Permission::Ask);
        agents.remember(&files("/Work", true), Permission::Allow);
        assert_eq!(agents.folders.len(), 1);
        assert_eq!(agents.decide(&files("/Work/a", true)), Permission::Allow);
        let first = Path::new(std::ffi::OsStr::from_bytes(b"/a/\xff"));
        let second = Path::new(std::ffi::OsStr::from_bytes(b"/a/\xfe"));
        assert!(!contains(first, second));
    }

    #[cfg(unix)]
    #[test]
    fn links_cannot_extend_a_folder_grant() {
        let root = std::env::temp_dir().join(format!("ep-links-{}", uuid::Uuid::new_v4()));
        let grant = root.join("grant");
        std::fs::create_dir_all(&grant).unwrap();
        let link = grant.join("redirect");
        std::os::unix::fs::symlink(root.join("outside"), &link).unwrap();
        let request = link.join("file");
        assert!(real_path(request.to_str().unwrap()).is_err());
        std::fs::create_dir(root.join("outside")).unwrap();
        assert!(!contains(&grant.canonicalize().unwrap(), &real_path(request.to_str().unwrap()).unwrap()));
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn paths_are_followed_to_where_they_lead() {
        let dir = std::env::temp_dir().join(format!("emupilot-agents-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let real = real_path(&dir.join("new").join("file.txt").to_string_lossy()).unwrap();
        assert!(
            real.ends_with(Path::new("new").join("file.txt")) && !real.to_string_lossy().starts_with(r"\\?\"),
            "{real:?}"
        );
        assert!(contains(&real_path(&dir.to_string_lossy()).unwrap(), &real));
        assert!(real_path("file.txt").is_err() && real_path(&dir.join("..").join("x").to_string_lossy()).is_err());
        std::fs::remove_dir_all(dir).unwrap();
    }
}
