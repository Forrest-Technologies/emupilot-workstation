//! The rights of adb or root: how somebody gives them to the app, and what it does with them for itself.

use crate::{
    app::{Allowed, Rights, RightsWork, Way},
    java,
};
use android_activity::AndroidApp;
use anyhow::{Context, Result, bail};
use emupilot_space::{power::Power, space::Shelf};
use std::{
    fs,
    path::PathBuf,
    process::{Command, Stdio},
    time::Duration,
};

const ADMIN: &str = "android.app.admin.DeviceAdminReceiver";

/// What it takes to ask for rights and to use them.
#[derive(Clone)]
pub struct Desk {
    pub app: AndroidApp,
    pub shelf: Shelf,
    pub helper: PathBuf,
}

impl Desk {
    /// How somebody with a computer, or with Shizuku, gives them. The first one is for adb.
    pub fn ways(&self) -> Result<Vec<Way>> {
        let mut power = Power::of(&self.shelf)?;
        let start = format!("{} power {}", self.helper.display(), power.word());
        let mut short = start.clone();
        // Before Android 11, other apps could read this file, and the secret in it. The storage may not be there yet.
        if AndroidApp::sdk_version() >= 30
            && let Ok(folder) = java::outside()
            && fs::write(folder.join("power.sh"), format!("exec {start}\n")).is_ok()
        {
            short = format!("sh {}", folder.join("power.sh").display());
        }
        let (command, secret) = (format!("adb shell {short}"), short == start);
        if power.how != command {
            power.how.clone_from(&command);
            power.save(&self.shelf)?;
        }
        Ok(vec![
            Way {
                title: "With a computer".into(),
                detail:
                    "Turn on USB debugging in the Developer options of Android, connect a cable, and run this on the \
                         computer."
                        .into(),
                command,
                secret,
            },
            Way {
                title: "With Shizuku".into(),
                detail: "In any terminal that has rish, the shell of Shizuku.".into(),
                command: format!("rish -c '{short}'"),
                secret,
            },
        ])
    }

    /// Which there are now, and what the app was allowed besides.
    pub fn look(&self) -> Result<(Rights, Allowed)> {
        let power = Power::of(&self.shelf)?;
        let mut allowed = java::allowed()?;
        let Ok((mut service, _)) = power.connect() else { return Ok((Rights::App, allowed)) };
        if service.program != self.helper {
            // The app was updated. The new program ends the old one.
            let _ = power.run(&[&self.helper.to_string_lossy(), "power", &power.word()], &[]);
            for _ in 0..30 {
                std::thread::sleep(Duration::from_millis(100));
                if let Ok((new, _)) = power.connect()
                    && new.program == self.helper
                {
                    service = new;
                    break;
                }
            }
        }
        if AndroidApp::sdk_version() > 31 {
            let watched = power.run(&["settings", "get", "global", PHANTOMS], &[]).and_then(|a| a.text());
            allowed.background &= watched.is_ok_and(|text| text == "false");
        }
        Ok((if service.is_root() { Rights::Root } else { Rights::Adb }, allowed))
    }

    /// Does what somebody asked for, and says what came of it, if that is not to be seen anyway.
    pub fn work(&self, work: RightsWork) -> Result<&'static str> {
        let package = java::package()?;
        let link = format!("package:{package}");
        let power = Power::of(&self.shelf)?;
        let has_power = power.connect().is_ok();
        let run = |words: &[&str]| power.run(words, &[]).and_then(|answer| answer.text());
        let sdk = AndroidApp::sdk_version();
        match work {
            RightsWork::Root => {
                let start = format!("{} power {}", self.helper.display(), power.word());
                let asked = Command::new("su").args(["-c", &start]).stdin(Stdio::null()).output();
                let answer = asked.ok().context(
                    "This device has no su. Root is only there after somebody unlocked the device and installed it, for \
                     example with Magisk.",
                )?;
                if !answer.status.success() {
                    let why = String::from_utf8_lossy(&answer.stderr).trim().to_owned();
                    bail!("Root was refused. {why}");
                }
                Ok("Programs in spaces can use root now.")
            }
            RightsWork::Stop => power.stop().map(|()| "Given up."),
            RightsWork::Background if has_power => {
                run(&["cmd", "deviceidle", "whitelist", &format!("+{package}")])?;
                // What follows is not there in every version, and what matters is that one of them is.
                let _ = run(&["cmd", "appops", "set", &package, "RUN_ANY_IN_BACKGROUND", "allow"]);
                let _ = run(&["settings", "put", "global", PHANTOMS, "false"]);
                let _ = run(&["device_config", "set_sync_disabled_for_tests", "persistent"]);
                let _ = run(&["device_config", "put", "activity_manager", "max_phantom_processes", "2147483647"]);
                Ok("Android leaves programs alone now.")
            }
            RightsWork::Background => {
                java::open("android.settings.REQUEST_IGNORE_BATTERY_OPTIMIZATIONS", Some(&link), &[]).map(|()| "")
            }
            RightsWork::Files if has_power && sdk >= 30 => {
                run(&["appops", "set", "--uid", &package, "MANAGE_EXTERNAL_STORAGE", "allow"])?;
                Ok("They are in /sdcard in every space.")
            }
            RightsWork::Files if sdk >= 30 => {
                let page = "android.settings.MANAGE_APP_ALL_FILES_ACCESS_PERMISSION";
                java::open(page, Some(&link), &[]).map(|()| "")
            }
            RightsWork::Files => {
                let both = ["android.permission.READ_EXTERNAL_STORAGE", "android.permission.WRITE_EXTERNAL_STORAGE"];
                java::wish(&self.app, &both).map(|()| "")
            }
            RightsWork::Screen => {
                java::open("android.settings.ACCESSIBILITY_SETTINGS", None, &[])?;
                Ok("Turn on EmuPilot there. If Android refuses, first allow restricted settings in the app info.")
            }
            RightsWork::Admin if has_power => {
                run(&["dpm", "set-active-admin", "--user", "current", &format!("{package}/{ADMIN}")])?;
                Ok("The app can lock the screen now.")
            }
            RightsWork::Admin => java::ask_for_admin().map(|()| ""),
        }
    }
}

/// Whether Android counts the programs that apps start, and ends some when there are too many.
const PHANTOMS: &str = "settings_enable_monitor_phantom_procs";
