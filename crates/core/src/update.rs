//! Updates of the app from its releases on GitHub.
//!
//! A new version is downloaded into the folder of the preferences, where it waits for the next start of the app. That
//! start puts the files in place. Windows does not let anyone change a program that runs, but it can be renamed.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, TryLockError};
use std::time::Duration;

use anyhow::{Context, Result, bail, ensure};
use semver::Version;
use serde::Deserialize;
use sha2::{Digest, Sha256};

use crate::download::{hidden, system_program};

pub const PAGE: &str = "https://github.com/Forrest-Technologies/emupilot-workstation/releases";
const LIST: &str = "https://api.github.com/repos/Forrest-Technologies/emupilot-workstation/releases?per_page=100";

/// Set by the workflow that makes releases. Other builds leave themselves alone.
const RELEASE: Option<&str> = match option_env!("EMUPILOT_RELEASE") {
    Some(version) if !version.is_empty() => Some(version),
    _ => None,
};
pub const IS_RELEASE: bool = RELEASE.is_some();
pub const VERSION: &str = match RELEASE {
    Some(version) => version,
    None => env!("CARGO_PKG_VERSION"),
};

/// What a release consists of. The app itself comes last, because without it nothing starts.
const FILES: [&str; 3] = ["emupilot-tools-arm64.exe", "emupilot-tools-x64.exe", APP];
const APP: &str = "emupilot-workstation.exe";

/// Gets the file behind an address.
pub type Fetch<'a> = &'a dyn Fn(&str, &Path) -> Result<()>;

#[derive(Debug, Clone, PartialEq)]
pub struct Update {
    pub version: Version,
    address: String,
    sha256: String,
}

/// Whether this is a preview, whose users also want the next one.
pub fn is_preview() -> bool {
    Version::parse(VERSION).is_ok_and(|v| !v.pre.is_empty())
}

/// Asks GitHub for a version that is newer than this one.
pub fn find(previews: bool, fetch: Fetch) -> Result<Option<Update>> {
    let list = std::env::temp_dir().join(format!("emupilot-releases-{}.json", uuid::Uuid::new_v4().simple()));
    fetch(LIST, &list)?;
    let text = fs::read(&list)?;
    let _ = fs::remove_file(&list);
    newest(&text, &Version::parse(VERSION)?, previews, std::env::consts::ARCH)
}

fn newest(list: &[u8], current: &Version, previews: bool, arch: &str) -> Result<Option<Update>> {
    #[derive(Deserialize)]
    struct Release {
        tag_name: String,
        draft: bool,
        prerelease: bool,
        assets: Vec<Asset>,
    }
    #[derive(Deserialize)]
    struct Asset {
        name: String,
        digest: Option<String>,
    }
    let arch = if arch == "aarch64" { "arm64" } else { "x64" };
    // A network that wants the user to sign in first answers with a page of its own.
    let releases: Vec<Release> = serde_json::from_slice(list).context("GitHub did not answer with its releases")?;
    let usable = releases.into_iter().filter(|r| !r.draft).filter_map(|r| {
        let version = Version::parse(r.tag_name.strip_prefix('v')?).ok()?;
        if (r.prerelease || !version.pre.is_empty()) && !previews {
            return None;
        }
        // The name that .github/package-release.sh gives it.
        let name = format!("emupilot-workstation-{version}-windows-{arch}.zip");
        let digest = r.assets.into_iter().find(|a| a.name == name)?.digest?;
        let sha256 = digest.strip_prefix("sha256:")?.to_ascii_lowercase();
        Some(Update { address: format!("{PAGE}/download/v{version}/{name}"), version, sha256 })
    });
    Ok(usable.filter(|u| u.version > *current).max_by(|a, b| a.version.cmp(&b.version)))
}

fn waiting_room(data: &Path) -> PathBuf {
    data.join("update")
}

/// Downloads an update and checks it, so that [`staged`] finds it. `goes_on` ends this by returning `false`.
pub fn prepare(data: &Path, update: &Update, fetch: Fetch, goes_on: &dyn Fn() -> bool) -> Result<()> {
    // The user can ask for what is already on its way.
    static BUSY: Mutex<()> = Mutex::new(());
    let _busy = loop {
        ensure!(goes_on(), "The download was cancelled.");
        match BUSY.try_lock() {
            Ok(guard) => break guard,
            Err(TryLockError::Poisoned(e)) => break e.into_inner(),
            Err(TryLockError::WouldBlock) => std::thread::sleep(Duration::from_millis(100)),
        }
    };
    let room = waiting_room(data);
    let ready = room.join(update.version.to_string());
    if is_complete(&ready) {
        return Ok(());
    }
    let partial = room.join("partial");
    for old in [&partial, &ready] {
        if old.exists() {
            fs::remove_dir_all(old)?;
        }
    }
    fs::create_dir_all(&partial)?;
    let archive = room.join("download.zip");
    let result = fetch(&update.address, &archive).and_then(|()| {
        let sum: String = Sha256::digest(fs::read(&archive)?).iter().map(|b| format!("{b:02x}")).collect();
        ensure!(sum == update.sha256, "The download is damaged. Its checksum is not the one that GitHub has.");
        unpack(&archive, &partial)?;
        ensure!(is_complete(&partial), "The download does not contain everything that belongs to the app.");
        ensure!(goes_on(), "The download was cancelled.");
        Ok(fs::rename(&partial, &ready)?)
    });
    let _ = fs::remove_file(&archive);
    if result.is_err() {
        let _ = fs::remove_dir_all(&partial);
    }
    result
}

/// The tar of Windows also reads ZIP files.
fn unpack(archive: &Path, folder: &Path) -> Result<()> {
    let mut command = hidden(&system_program("tar"));
    let output = command.arg("-xf").arg(archive).arg("-C").arg(folder).args(["--strip-components", "1"]).output();
    let output = output.context("starting tar")?;
    if !output.status.success() {
        bail!("The download could not be unpacked: {}", String::from_utf8_lossy(&output.stderr).trim());
    }
    Ok(())
}

fn is_complete(folder: &Path) -> bool {
    FILES.iter().all(|name| fs::metadata(folder.join(name)).is_ok_and(|m| m.is_file() && m.len() > 0))
}

/// The folder of the newest update that waits to be installed. Those that are of no use any more are deleted.
pub fn staged(data: &Path) -> Option<PathBuf> {
    staged_after(data, &Version::parse(VERSION).ok()?)
}

fn staged_after(data: &Path, current: &Version) -> Option<PathBuf> {
    let folders = fs::read_dir(waiting_room(data)).ok()?.flatten().map(|e| e.path());
    let version = |path: &PathBuf| Version::parse(path.file_name()?.to_str()?).ok();
    let mut found: Vec<(Version, PathBuf)> = folders.filter_map(|p| Some((version(&p)?, p))).collect();
    found.sort();
    let newest = found.pop_if(|(version, path)| *version > *current && is_complete(path));
    for (_, path) in found {
        let _ = fs::remove_dir_all(path);
    }
    newest.map(|(_, path)| path)
}

/// Throws away what waits to be installed.
pub fn forget(data: &Path) {
    let _ = fs::remove_dir_all(waiting_room(data));
}

fn failure(data: &Path) -> PathBuf {
    data.join("failed-update")
}

/// Remembers that an update did not work here, so that it is not downloaded every day.
pub fn has_failed(data: &Path, staged: &Path) {
    let _ = fs::write(failure(data), staged.file_name().unwrap_or_default().as_encoded_bytes());
}

/// Whether [`has_failed`] was called for this update.
pub fn failed_before(data: &Path, update: &Update) -> bool {
    fs::read_to_string(failure(data)).is_ok_and(|version| version == update.version.to_string())
}

/// Whether files next to the app can be replaced, which for example takes an administrator in `Program Files`.
pub fn can_install(app: &Path) -> bool {
    let probe = app.with_added_extension("probe");
    let possible = fs::write(&probe, []).is_ok();
    let _ = fs::remove_file(probe);
    possible
}

/// Replaces the app and what belongs to it with an update. The old files stay under another name for as long as they
/// are in use, and [`clean_up`] deletes them. If anything goes wrong, everything stays as it was.
pub fn install(staged: &Path, app: &Path) -> Result<Installed> {
    // The user may have renamed the app.
    let target = |name: &str| if name == APP { app.to_owned() } else { app.with_file_name(name) };
    let fresh = |path: &Path| path.with_added_extension("new");
    let result = FILES.iter().try_for_each(|name| {
        // The update can be on another drive, and from there the copy may take a while or not fit.
        let copy = fresh(&target(name));
        fs::copy(staged.join(name), &copy).with_context(|| format!("writing {}", copy.display()))?;
        Ok(fs::File::options().write(true).open(&copy)?.sync_all()?)
    });
    let mut installed = Installed(Vec::new());
    let result = result.and_then(|()| {
        FILES.iter().try_for_each(|name| {
            let path = target(name);
            let old = path.exists().then(|| free_name(&path));
            if let Some(old) = &old {
                fs::rename(&path, old).with_context(|| format!("replacing {}", path.display()))?;
            }
            installed.0.push((path.clone(), old));
            fs::rename(fresh(&path), &path).with_context(|| format!("replacing {}", path.display()))
        })
    });
    // An update that cannot be installed would be in the way at every start.
    let _ = fs::remove_dir_all(staged);
    if let Err(e) = result {
        installed.undo();
        FILES.iter().for_each(|name| drop(fs::remove_file(fresh(&target(name)))));
        return Err(e);
    }
    Ok(installed)
}

/// The files that an update has put in place, and where the ones before them are.
#[must_use]
pub struct Installed(Vec<(PathBuf, Option<PathBuf>)>);

impl Installed {
    /// Brings the old files back.
    pub fn undo(self) {
        for (path, old) in self.0.iter().rev() {
            let _ = fs::remove_file(path);
            if let Some(old) = old {
                let _ = fs::rename(old, path);
            }
        }
    }
}

fn free_name(path: &Path) -> PathBuf {
    let mut names = (1..).map(|n| path.with_added_extension(format!("{n}.old")));
    names.find(|n| !n.exists()).unwrap()
}

/// Deletes what [`install`] has replaced, unless it still runs, for example to serve the disk of a virtual machine.
pub fn clean_up(app: &Path) {
    let (Some(folder), Some(own)) = (app.parent(), app.file_name()) else { return };
    let own = own.to_string_lossy();
    for path in fs::read_dir(folder).into_iter().flatten().flatten().map(|e| e.path()) {
        let name = path.file_name().unwrap_or_default().to_string_lossy();
        let rest = FILES.iter().chain([&&*own]).find_map(|f| name.strip_prefix(f));
        let number = rest.and_then(|r| r.strip_prefix('.')?.strip_suffix(".old"));
        if number.is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit())) {
            let _ = fs::remove_file(path);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Folder(PathBuf);

    impl Folder {
        fn new() -> Self {
            let folder = std::env::temp_dir().join(format!("epu-ü-{}", uuid::Uuid::new_v4()));
            fs::create_dir_all(&folder).unwrap();
            Self(folder)
        }

        /// A folder with the files of a release, which all contain `text`.
        fn release(&self, name: &str, text: &str) -> PathBuf {
            let folder = self.0.join(name);
            fs::create_dir_all(&folder).unwrap();
            FILES.iter().for_each(|f| fs::write(folder.join(f), text).unwrap());
            folder
        }
    }

    impl Drop for Folder {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn version(text: &str) -> Version {
        Version::parse(text).unwrap()
    }

    fn names(folder: &Path) -> Vec<String> {
        let entries = fs::read_dir(folder).unwrap().map(|e| e.unwrap().file_name().into_string().unwrap());
        let mut names: Vec<_> = entries.collect();
        names.sort();
        names
    }

    fn list(releases: &[(&str, bool, bool)]) -> Vec<u8> {
        let release = |(tag, draft, prerelease): &(&str, bool, bool)| {
            let asset = |arch: &str| {
                let name = format!("emupilot-workstation-{}-windows-{arch}.zip", &tag[1..]);
                serde_json::json!({ "name": name, "digest": format!("sha256:{arch}"), "size": 1 })
            };
            let assets = [serde_json::json!({ "name": "SHA256SUMS", "digest": null }), asset("x64"), asset("arm64")];
            serde_json::json!({ "tag_name": tag, "draft": draft, "prerelease": prerelease, "assets": assets })
        };
        serde_json::to_vec(&releases.iter().map(release).collect::<Vec<_>>()).unwrap()
    }

    #[test]
    fn the_newest_suitable_release_is_chosen() {
        let list = list(&[
            ("v0.2.0-preview.9", false, true),
            ("v0.2.0-preview.10", false, true),
            ("v0.3.0", true, false),
            ("v0.1.1", false, false),
            ("nightly", false, false),
        ]);
        let find = |current: &str, previews| {
            let found = newest(&list, &version(current), previews, "x86_64").unwrap();
            found.map(|u| u.version.to_string())
        };
        assert_eq!(find("0.1.0", true).as_deref(), Some("0.2.0-preview.10"));
        assert_eq!(find("0.1.0", false).as_deref(), Some("0.1.1"));
        assert_eq!(find("0.1.1-preview.3", false).as_deref(), Some("0.1.1"));
        assert_eq!(find("0.1.1", false), None);
        assert_eq!(find("0.2.0-preview.10", true), None);
        assert_eq!(find("0.2.0", true), None);
        let update = newest(&list, &version("0.1.0"), false, "aarch64").unwrap().unwrap();
        assert!(update.address.ends_with("/releases/download/v0.1.1/emupilot-workstation-0.1.1-windows-arm64.zip"));
        assert_eq!(update.sha256, "arm64");
        assert!(newest(b"<html>Sign in</html>", &version("0.1.0"), true, "x86_64").is_err());
    }

    #[test]
    #[ignore = "needs GitHub"]
    fn github_lists_its_releases() {
        let folder = Folder::new();
        let found = find(true, &|url, target| crate::download::download(url, target, &|_| true)).unwrap();
        println!("{found:?}");
        let missing = format!("{PAGE}/download/v0.0.0/missing.zip");
        let error = crate::download::download(&missing, &folder.0.join("x"), &|_| true).unwrap_err();
        assert!(error.to_string().contains("404"), "{error}");
        assert!(names(&folder.0).is_empty());
    }

    #[test]
    #[cfg(any(windows, target_os = "macos"))]
    fn an_update_is_downloaded_and_checked() {
        let folder = Folder::new();
        folder.release("emupilot-workstation-9.0.0-windows-x64", "new");
        let archive = folder.0.join("source.zip");
        let mut tar = hidden(&system_program("tar"));
        tar.args(["--format", "zip", "-cf"]).arg(&archive).arg("-C").arg(&folder.0);
        assert!(tar.arg("emupilot-workstation-9.0.0-windows-x64").status().unwrap().success());
        let sum: String = Sha256::digest(fs::read(&archive).unwrap()).iter().map(|b| format!("{b:02x}")).collect();
        let update = Update { version: version("9.0.0"), address: "address".into(), sha256: sum };
        let data = folder.0.join("data");
        let fetch = |address: &str, target: &Path| {
            assert_eq!(address, "address");
            fs::copy(&archive, target)?;
            Ok(())
        };
        let damaged = Update { sha256: "0".repeat(64), ..update.clone() };
        assert!(prepare(&data, &damaged, &fetch, &|| true).unwrap_err().to_string().contains("damaged"));
        assert_eq!(staged_after(&data, &version("1.0.0")), None);
        assert!(names(&data.join("update")).is_empty());
        assert!(prepare(&data, &update, &fetch, &|| false).unwrap_err().to_string().contains("cancelled"));
        assert_eq!(staged_after(&data, &version("1.0.0")), None);
        prepare(&data, &update, &fetch, &|| true).unwrap();
        let staged = staged_after(&data, &version("1.0.0")).unwrap();
        assert_eq!(fs::read_to_string(staged.join(APP)).unwrap(), "new");
        // It is there already.
        prepare(&data, &update, &|_, _| bail!("not again"), &|| true).unwrap();
        assert!(!failed_before(&data, &update));
        has_failed(&data, &staged);
        assert!(failed_before(&data, &update));
        assert_eq!(staged_after(&data, &version("9.0.0")), None);
        assert!(names(&data.join("update")).is_empty());
    }

    #[test]
    fn only_complete_newer_updates_are_installed() {
        let folder = Folder::new();
        folder.release("update/0.9.0", "older");
        folder.release("update/1.1.0", "new");
        let broken = folder.release("update/1.2.0", "broken");
        fs::remove_file(broken.join(APP)).unwrap();
        assert_eq!(staged_after(&folder.0, &version("1.0.0")), None);
        let wanted = folder.release("update/1.10.0", "newest");
        folder.release("update/1.9.0", "new");
        assert_eq!(staged_after(&folder.0, &version("1.0.0")), Some(wanted));
        assert_eq!(names(&folder.0.join("update")), ["1.10.0"]);
    }

    #[test]
    fn files_are_replaced_and_cleaned_up() {
        let folder = Folder::new();
        let place = folder.release("app", "old");
        let app = place.join("My EmuPilot.exe");
        fs::rename(place.join(APP), &app).unwrap();
        fs::write(place.join("notes.old"), "mine").unwrap();
        assert!(can_install(&app));
        for text in ["one", "two"] {
            let _ = install(&folder.release("staged", text), &app).unwrap();
            for name in ["My EmuPilot.exe", FILES[0], FILES[1]] {
                assert_eq!(fs::read_to_string(place.join(name)).unwrap(), text);
            }
            assert!(!folder.0.join("staged").exists());
        }
        assert_eq!(fs::read_to_string(place.join("My EmuPilot.exe.1.old")).unwrap(), "old");
        assert!(place.join("My EmuPilot.exe.2.old").exists());
        // The new version does not start.
        install(&folder.release("staged", "three"), &app).unwrap().undo();
        assert_eq!(fs::read_to_string(&app).unwrap(), "two");
        clean_up(&app);
        assert_eq!(names(&place), ["My EmuPilot.exe", FILES[0], FILES[1], "notes.old"]);
    }

    #[test]
    fn a_failed_update_changes_nothing() {
        let folder = Folder::new();
        let place = folder.release("app", "old");
        let app = place.join(APP);
        let before = names(&place);
        let staged = folder.release("staged", "new");
        fs::remove_file(staged.join(APP)).unwrap();
        assert!(install(&staged, &app).is_err());
        // Here the tools are replaced already when it turns out that nobody may touch the app.
        #[cfg(windows)]
        {
            let mut options = fs::File::options();
            let _open = std::os::windows::fs::OpenOptionsExt::share_mode(options.read(true), 0).open(&app).unwrap();
            assert!(install(&folder.release("staged", "new"), &app).is_err());
        }
        assert_eq!(names(&place), before);
        assert_eq!(fs::read_to_string(place.join(FILES[0])).unwrap(), "old");
    }
}
