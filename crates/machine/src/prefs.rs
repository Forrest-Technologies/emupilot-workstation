//! Per-user preferences and the library shown in the sidebar.

use std::net::Ipv4Addr;
use std::path::{Path, PathBuf};

use anyhow::{Result, bail};
use serde::{Deserialize, Serialize};

use crate::agents::Agents;
use crate::model::write_atomic;

/// A /24 network served by QEMU's built-in DHCP.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Subnet {
    pub base: Ipv4Addr,
    pub dhcp_first: u8,
}

impl Subnet {
    pub fn parse(base: &str, dhcp_first: &str) -> Result<Self> {
        let Ok(base) = base.trim().parse::<Ipv4Addr>() else { bail!("'{base}' is not a valid subnet address.") };
        if !base.is_private() || base.octets()[3] != 0 {
            bail!("Use a private subnet address that ends in .0, such as 192.168.80.0.");
        }
        // .1 through .3 are the gateway, host and DNS addresses. QEMU leases 16 addresses.
        match dhcp_first.trim().parse::<u8>() {
            Ok(first) if (4..=239).contains(&first) => Ok(Self { base, dhcp_first: first }),
            _ => bail!("The first DHCP address must be between 4 and 239."),
        }
    }

    pub fn cidr(&self) -> String {
        format!("{}/24", self.base)
    }

    pub fn dhcp_start(&self) -> Ipv4Addr {
        let [a, b, c, _] = self.base.octets();
        Ipv4Addr::new(a, b, c, self.dhcp_first)
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Networks {
    pub nat: Subnet,
    pub host_only: Subnet,
    pub segments: Vec<String>,
}

impl Default for Networks {
    fn default() -> Self {
        Self {
            nat: Subnet { base: Ipv4Addr::new(192, 168, 80, 0), dhcp_first: 128 },
            host_only: Subnet { base: Ipv4Addr::new(192, 168, 81, 0), dhcp_first: 128 },
            segments: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum OnClose {
    #[default]
    Ask,
    RunInBackground,
    PowerOff,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Stretch {
    /// One guest pixel per screen pixel.
    None,
    #[default]
    KeepAspect,
    Free,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Prefs {
    pub vm_folder: Option<PathBuf>,
    pub qemu_dir: Option<PathBuf>,
    pub library: Vec<PathBuf>,
    pub favorites: Vec<PathBuf>,
    pub open_tabs: Vec<PathBuf>,
    pub show_library: bool,
    pub library_width: i32,
    pub show_thumbnails: bool,
    pub show_status_bar: bool,
    pub stretch: Stretch,
    pub reopen_tabs: bool,
    pub grab_on_key: bool,
    pub grab_on_click: bool,
    /// Guests that share the host's pointer get the keyboard while it is over them.
    pub grab_on_motion: bool,
    pub on_close: OnClose,
    /// left, top, right, bottom of the restored window
    pub window: Option<[i32; 4]>,
    pub maximized: bool,
    pub networks: Networks,
    pub agents: Agents,
    /// Looks for new versions of the app and gets them.
    pub update: bool,
    /// Also gets previews. Until the user decides, those who use one do.
    pub update_to_previews: Option<bool>,
}

impl Default for Prefs {
    fn default() -> Self {
        Self {
            vm_folder: None,
            qemu_dir: None,
            library: Vec::new(),
            favorites: Vec::new(),
            open_tabs: Vec::new(),
            show_library: true,
            library_width: 230,
            show_thumbnails: false,
            show_status_bar: true,
            stretch: Stretch::default(),
            reopen_tabs: true,
            grab_on_key: true,
            grab_on_click: true,
            grab_on_motion: true,
            on_close: OnClose::default(),
            window: None,
            maximized: false,
            networks: Networks::default(),
            agents: Agents::default(),
            update: true,
            update_to_previews: None,
        }
    }
}

impl Prefs {
    /// A damaged file is set aside so the app still starts.
    pub fn load(path: &Path) -> Self {
        let Ok(text) = std::fs::read_to_string(path) else { return Self::default() };
        serde_json::from_str(&text).unwrap_or_else(|_| {
            let _ = std::fs::rename(path, path.with_extension("damaged.json"));
            Self::default()
        })
    }

    pub fn save(&self, path: &Path) -> Result<()> {
        write_atomic(path, &serde_json::to_vec_pretty(self)?)
    }

    pub fn vm_folder(&self) -> PathBuf {
        self.vm_folder.clone().unwrap_or_else(|| {
            let home = std::env::var_os("USERPROFILE").map_or_else(|| PathBuf::from(r"C:\"), PathBuf::from);
            home.join("Virtual Machines")
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn subnets_are_validated() {
        let s = Subnet::parse("192.168.80.0", "128").unwrap();
        assert_eq!(s.cidr(), "192.168.80.0/24");
        assert_eq!(s.dhcp_start().to_string(), "192.168.80.128");
        for (base, first) in
            [("8.8.8.0", "128"), ("192.168.80.5", "128"), ("x", "128"), ("10.0.0.0", "2"), ("10.0.0.0", "300")]
        {
            assert!(Subnet::parse(base, first).is_err(), "{base} {first}");
        }
    }

    #[test]
    fn damaged_preferences_are_set_aside() {
        let dir = std::env::temp_dir().join(format!("emupilot-prefs-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("preferences.json");
        std::fs::write(&path, "{ nope").unwrap();
        assert_eq!(Prefs::load(&path), Prefs::default());
        assert!(dir.join("preferences.damaged.json").exists());
        std::fs::write(&path, r#"{ "library_width": 300 }"#).unwrap();
        assert_eq!(Prefs::load(&path).library_width, 300);
        std::fs::remove_dir_all(dir).unwrap();
    }
}
