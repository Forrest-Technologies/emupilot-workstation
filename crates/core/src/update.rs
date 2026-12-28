//! Updates of the app from its releases on GitHub.
//!
//! A new version is downloaded into the folder of the preferences, where it waits for the next start of the app. That
//! start puts the files in place. Windows does not let anyone change a program that runs, but it can be renamed.
//!
//! The version before stays until the new one has proved itself, see [`Trial`].

use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, TryLockError};
use std::time::Duration;

use anyhow::{Context, Result, bail, ensure};
use semver::Version;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::download::{hidden, system_program};

/// A private per-user download must never replace a privileged or system-managed executable.
#[cfg(unix)]
pub fn user_install(app: &Path) -> bool {
    use std::os::unix::fs::MetadataExt;
    // SAFETY: process identity queries take no pointers and have no side effects.
    let (uid, euid, gid, egid) = unsafe { (libc::getuid(), libc::geteuid(), libc::getgid(), libc::getegid()) };
    let owned = |path: &Path| path.symlink_metadata().is_ok_and(|m| m.uid() == uid && m.mode() & 0o6022 == 0);
    uid != 0 && uid == euid && gid == egid && owned(app) && app.parent().is_some_and(owned)
}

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
#[cfg(windows)]
const FILES: [&str; 3] = ["emupilot-tools-arm64.exe", "emupilot-tools-x64.exe", APP];
#[cfg(windows)]
const APP: &str = "emupilot-workstation.exe";
#[cfg(unix)]
const APP: &str = "emupilot-workstation";
#[cfg(unix)]
const FILES: [&str; 2] = ["emupilot-console", APP];

fn asset(version: &str, arch: &str, os: &str) -> String {
    match os {
        "linux" | "macos" => format!("emupilot-console-{version}-{os}-{arch}.tar.gz"),
        "android" => format!("emupilot-{version}-android-{arch}.apk"),
        _ => format!("emupilot-workstation-{version}-windows-{arch}.zip"),
    }
}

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
    find_in(&std::env::temp_dir(), previews, fetch)
}

impl Update {
    pub fn url(&self) -> &str {
        &self.address
    }
}

/// Android has a private app directory instead of a writable system temporary directory.
pub fn find_in(folder: &Path, previews: bool, fetch: Fetch) -> Result<Option<Update>> {
    let list = folder.join(format!("emupilot-releases-{}.json", uuid::Uuid::new_v4().simple()));
    let result = fetch(LIST, &list).and_then(|()| Ok(fs::read(&list)?));
    let _ = fs::remove_file(list.with_added_extension("partial"));
    let text = result?;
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
        let name = asset(&version.to_string(), arch, std::env::consts::OS);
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
    let partial = room.join(PARTIAL);
    for old in [&partial, &ready] {
        if old.exists() {
            fs::remove_dir_all(old)?;
        }
    }
    fs::create_dir_all(&partial)?;
    let archive = room.join(ARCHIVE);
    let result = fetch(&update.address, &archive).and_then(|()| {
        let sum: String = Sha256::digest(fs::read(&archive)?).iter().map(|b| format!("{b:02x}")).collect();
        ensure!(sum == update.sha256, "The download is damaged. Its checksum is not the one that GitHub has.");
        unpack(&room)?;
        ensure!(is_complete(&partial), "The download does not contain everything that belongs to the app.");
        // It may stay here for days, and must not turn out to be empty after a power failure.
        FILES.iter().try_for_each(|name| flush(&partial.join(name)))?;
        ensure!(goes_on(), "The download was cancelled.");
        Ok(fs::rename(&partial, &ready)?)
    });
    let _ = fs::remove_file(&archive);
    if result.is_err() {
        let _ = fs::remove_dir_all(&partial);
    }
    result
}

#[cfg(windows)]
const ARCHIVE: &str = "download.zip";
#[cfg(unix)]
const ARCHIVE: &str = "download.tar.gz";
const PARTIAL: &str = "partial";

/// The tar of Windows also reads ZIP files. It may not understand every letter in the path to the user's folder.
fn unpack(room: &Path) -> Result<()> {
    let mut command = hidden(&system_program("tar"));
    command.current_dir(room).args(["-xf", ARCHIVE, "-C", PARTIAL, "--strip-components", "1"]);
    let output = command.output().context("starting tar")?;
    if !output.status.success() {
        bail!("The download could not be unpacked: {}", String::from_utf8_lossy(&output.stderr).trim());
    }
    // The top-level Mac launchers are relative symlinks. Stage the real executables.
    #[cfg(target_os = "macos")]
    {
        let dir = room.join(PARTIAL);
        for name in FILES {
            fs::rename(dir.join("EmuPilot Workstation.app/Contents/MacOS").join(name), dir.join(name))?;
        }
    }
    Ok(())
}

fn flush(file: &Path) -> Result<()> {
    Ok(fs::File::options().write(true).open(file)?.sync_all()?)
}

fn is_complete(folder: &Path) -> bool {
    FILES.iter().all(|name| fs::metadata(folder.join(name)).is_ok_and(|m| m.is_file() && m.len() > 0))
}

/// The folder of the newest update that waits to be installed. Those that are of no use any more are deleted, and so are
/// `previews` that the user does not want.
pub fn staged(data: &Path, previews: bool) -> Option<PathBuf> {
    staged_after(data, &Version::parse(VERSION).ok()?, previews)
}

fn staged_after(data: &Path, current: &Version, previews: bool) -> Option<PathBuf> {
    let folders = fs::read_dir(waiting_room(data)).ok()?.flatten().map(|e| e.path());
    let version = |path: &PathBuf| Version::parse(path.file_name()?.to_str()?).ok();
    let mut found: Vec<(Version, PathBuf)> = folders.filter_map(|p| Some((version(&p)?, p))).collect();
    found.sort();
    let wanted = |(version, path): &(Version, PathBuf)| {
        *version > *current && (previews || version.pre.is_empty()) && is_complete(path)
    };
    let newest = found.iter().rposition(wanted).map(|n| found.remove(n));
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

/// Remembers that a version does not run here, so that it is not downloaded every day.
pub fn has_failed(data: &Path, version: &str) {
    let _ = fs::write(failure(data), version);
}

/// Remembers that the files of an update could not be put in place. That may work another time, but not for ever.
pub fn could_not_install(data: &Path, version: &str) {
    const ATTEMPTS: usize = 3;
    let earlier = fs::read_to_string(failure(data)).unwrap_or_default();
    let count = earlier.strip_prefix(version).and_then(|rest| rest.trim().parse().ok()).unwrap_or(0) + 1;
    has_failed(data, &if count < ATTEMPTS { format!("{version} {count}") } else { version.to_owned() });
}

/// Whether this update is known not to work.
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

/// How often a version may end early. That can have other reasons, for example a power failure.
const ATTEMPTS: u32 = 2;

/// What an update has replaced. The file stays next to the app until the new version has run for a while. If it cannot
/// do that, the old files come back.
#[derive(Serialize, Deserialize)]
struct Trial {
    version: String,
    /// The names of the new files, and of those that were there before.
    files: Vec<(String, Option<String>)>,
    /// How often the new version was started.
    starts: u32,
}

impl Trial {
    fn file(app: &Path) -> PathBuf {
        app.with_added_extension("trial")
    }

    /// `None` if there is no trial.
    fn read(app: &Path) -> Result<Option<Self>> {
        patiently(|| match fs::read(Self::file(app)) {
            Ok(text) => Ok(Some(serde_json::from_slice(&text)?)),
            Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e.into()),
        })
        .context("reading how the last update went")
    }

    /// Replaces the file at once, so that it is never half written.
    fn write(&self, app: &Path) -> Result<()> {
        let file = Self::file(app);
        let fresh = file.with_added_extension("new");
        patiently(|| {
            fs::write(&fresh, serde_json::to_vec(self)?)?;
            flush(&fresh)?;
            Ok(fs::rename(&fresh, &file)?)
        })
        .with_context(|| format!("writing {}", file.display()))
    }
}

/// Tries something with a file again for a moment, because virus scanners hold on to new files.
fn patiently<T>(work: impl Fn() -> Result<T>) -> Result<T> {
    let mut attempts = 0..20;
    loop {
        match work() {
            Err(_) if attempts.next().is_some() => std::thread::sleep(Duration::from_millis(100)),
            result => return result,
        }
    }
}

/// Replaces the app and what belongs to it with an update, which begins its trial. If anything goes wrong, everything
/// stays as it was.
pub fn install(staged: &Path, app: &Path) -> Result<()> {
    // The user may have renamed the app.
    let target = |name: &str| if name == APP { app.to_owned() } else { app.with_file_name(name) };
    let fresh = |path: &Path| path.with_added_extension("new");
    let place = || -> Result<()> {
        for name in FILES {
            // The update can be on another drive, and from there the copy may take a while or not fit.
            let copy = fresh(&target(name));
            fs::copy(staged.join(name), &copy).with_context(|| format!("writing {}", copy.display()))?;
            flush(&copy)?;
        }
        let text = |path: &Path| path.file_name().unwrap_or_default().to_string_lossy().into_owned();
        let files = FILES.map(target).map(|path| (text(&path), path.exists().then(|| text(&free_name(&path)))));
        let version = text(staged);
        Trial { version, files: files.to_vec(), starts: 0 }.write(app)?;
        for (path, (_, old)) in FILES.map(target).iter().zip(files) {
            let put =
                |from: &Path, to: &Path| fs::rename(from, to).with_context(|| format!("replacing {}", path.display()));
            if let Some(old) = old {
                put(path, &path.with_file_name(old))?;
            }
            put(&fresh(path), path)?;
        }
        Ok(())
    };
    let result = place();
    // An update that cannot be installed would be in the way at every start.
    let _ = fs::remove_dir_all(staged);
    if result.is_err() {
        let _ = undo(app);
        FILES.iter().for_each(|name| drop(fs::remove_file(fresh(&target(name)))));
    }
    result
}

/// Brings back the files from before the trial of an update. If that fails, the trial goes on, and nothing that is
/// needed for another attempt is gone.
pub fn undo(app: &Path) -> Result<()> {
    let Some(mut trial) = Trial::read(app)? else { return Ok(()) };
    // If this does not get to its end, the next start goes on with it.
    trial.starts = ATTEMPTS;
    let _ = trial.write(app);
    // The app is the last of the files, and here the first. It must not be left with older tools.
    for (name, old) in trial.files.iter().rev() {
        let path = app.with_file_name(name);
        let old = old.as_ref().map(|old| path.with_file_name(old));
        // This one was not replaced yet, or is back already.
        if old.as_ref().is_some_and(|old| !old.exists()) {
            continue;
        }
        // A program that runs can be renamed, but not deleted.
        let aside = path.exists().then(|| free_name(&path));
        let restore = || format!("restoring {}", path.display());
        if let Some(aside) = &aside {
            patiently(|| Ok(fs::rename(&path, aside)?)).with_context(restore)?;
        }
        if let Some(old) = old
            && let Err(e) = patiently(|| Ok(fs::rename(&old, &path)?))
        {
            if let Some(aside) = &aside {
                let _ = patiently(|| Ok(fs::rename(aside, &path)?));
            }
            return Err(e).with_context(restore);
        }
        aside.into_iter().for_each(|aside| drop(fs::remove_file(aside)));
    }
    Ok(fs::remove_file(Trial::file(app))?)
}

/// What to do when the app starts.
#[derive(Debug, PartialEq)]
pub enum Start {
    Normal,
    /// This version has to prove itself, see [`confirm`].
    OnTrial,
    /// This version did not get that far before. [`undo`] should bring back the one before it.
    Failed(String),
}

/// Counts a start of the app.
pub fn starting(app: &Path) -> Start {
    let mut trial = match Trial::read(app) {
        Ok(Some(trial)) => trial,
        Ok(None) => {
            clean_up(app);
            return Start::Normal;
        }
        // The old files stay until this version has shown that it works.
        Err(_) => return Start::OnTrial,
    };
    if trial.starts >= ATTEMPTS {
        return Start::Failed(trial.version);
    }
    trial.starts += 1;
    let _ = trial.write(app);
    Start::OnTrial
}

/// Whether the version on trial has at least started.
pub fn has_started(app: &Path) -> bool {
    matches!(Trial::read(app), Ok(None | Some(Trial { starts: 1.., .. })))
}

/// Whether the files from before an update are still needed.
pub fn is_on_trial(app: &Path) -> bool {
    Trial::file(app).exists()
}

/// Ends the trial of a version that works.
pub fn confirm(app: &Path) {
    let _ = fs::remove_file(Trial::file(app));
    clean_up(app);
}

fn free_name(path: &Path) -> PathBuf {
    let mut names = (1..).map(|n| path.with_added_extension(format!("{n}.old")));
    names.find(|n| !n.exists()).unwrap()
}

/// Deletes what [`install`] has replaced, unless it still runs, for example to serve the disk of a virtual machine.
fn clean_up(app: &Path) {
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
                let name = asset(&tag[1..], arch, std::env::consts::OS);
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
        assert!(update.address.ends_with(&asset("0.1.1", "arm64", std::env::consts::OS)));
        assert_eq!(asset("1", "x64", "windows"), "emupilot-workstation-1-windows-x64.zip");
        assert_eq!(asset("1", "arm64", "macos"), "emupilot-console-1-macos-arm64.tar.gz");
        assert_eq!(asset("1", "x64", "linux"), "emupilot-console-1-linux-x64.tar.gz");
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
    fn an_update_is_downloaded_and_checked() {
        let folder = Folder::new();
        let source = "package";
        folder.release(
            if cfg!(target_os = "macos") { "package/EmuPilot Workstation.app/Contents/MacOS" } else { source },
            "new",
        );
        let archive = folder.0.join(ARCHIVE);
        let mut tar = hidden(&system_program("tar"));
        if cfg!(windows) {
            tar.args(["--format", "zip", "-cf"]);
        } else {
            tar.arg("-czf");
        }
        assert!(tar.arg(&archive).arg("-C").arg(&folder.0).arg(source).status().unwrap().success());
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
        assert_eq!(staged_after(&data, &version("1.0.0"), false), None);
        assert!(names(&data.join("update")).is_empty());
        assert!(prepare(&data, &update, &fetch, &|| false).unwrap_err().to_string().contains("cancelled"));
        assert_eq!(staged_after(&data, &version("1.0.0"), false), None);
        prepare(&data, &update, &fetch, &|| true).unwrap();
        let staged = staged_after(&data, &version("1.0.0"), false).unwrap();
        assert_eq!(fs::read_to_string(staged.join(APP)).unwrap(), "new");
        // It is there already.
        prepare(&data, &update, &|_, _| bail!("not again"), &|| true).unwrap();
        assert!(!failed_before(&data, &update));
        for known in [false, false, true] {
            could_not_install(&data, "9.0.0");
            assert_eq!(failed_before(&data, &update), known);
        }
        has_failed(&data, "8.0.0");
        assert!(!failed_before(&data, &update));
        has_failed(&data, "9.0.0");
        assert!(failed_before(&data, &update));
        assert_eq!(staged_after(&data, &version("9.0.0"), false), None);
        assert!(names(&data.join("update")).is_empty());
    }

    #[test]
    fn only_complete_newer_updates_are_installed() {
        let folder = Folder::new();
        folder.release("update/0.9.0", "older");
        let complete = folder.release("update/1.1.0", "new");
        let broken = folder.release("update/1.2.0", "broken");
        fs::remove_file(broken.join(APP)).unwrap();
        assert_eq!(staged_after(&folder.0, &version("1.0.0"), false), Some(complete));
        let wanted = folder.release("update/1.10.0", "newest");
        folder.release("update/1.9.0", "new");
        assert_eq!(staged_after(&folder.0, &version("1.0.0"), false), Some(wanted));
        assert_eq!(names(&folder.0.join("update")), ["1.10.0"]);
        // Another copy of the app may have left a preview here.
        let preview = folder.release("update/2.0.0-preview.1", "preview");
        assert_eq!(staged_after(&folder.0, &version("1.0.0"), true), Some(preview));
        folder.release("update/1.10.0", "newest");
        assert_eq!(staged_after(&folder.0, &version("1.0.0"), false).unwrap().file_name().unwrap(), "1.10.0");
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
        let files = FILES.map(|name| if name == APP { "My EmuPilot.exe" } else { name });
        let check = |text: &str| {
            for name in files {
                assert_eq!(fs::read_to_string(place.join(name)).unwrap(), text);
            }
        };
        let mut clean = files.to_vec();
        clean.push("notes.old");
        clean.sort();
        install(&folder.release("1.1.0", "one"), &app).unwrap();
        check("one");
        assert!(!folder.0.join("1.1.0").exists() && !has_started(&app));
        // The old files stay until the new version has run for a while.
        assert_eq!(starting(&app), Start::OnTrial);
        assert!(has_started(&app));
        assert_eq!(fs::read_to_string(place.join("My EmuPilot.exe.1.old")).unwrap(), "old");
        confirm(&app);
        assert_eq!(names(&place), clean);
        assert_eq!(starting(&app), Start::Normal);
        // This one never gets that far.
        install(&folder.release("1.2.0", "two"), &app).unwrap();
        assert_eq!([starting(&app), starting(&app)], [Start::OnTrial, Start::OnTrial]);
        assert_eq!(starting(&app), Start::Failed("1.2.0".into()));
        check("two");
        undo(&app).unwrap();
        check("one");
        assert_eq!(starting(&app), Start::Normal);
        assert_eq!(names(&place), clean);
        // Nothing is deleted when it is not clear what happened.
        install(&folder.release("1.2.1", "two"), &app).unwrap();
        fs::write(Trial::file(&app), "").unwrap();
        assert_eq!(starting(&app), Start::OnTrial);
        assert!(undo(&app).is_err());
        assert_eq!(fs::read_to_string(place.join("My EmuPilot.exe.1.old")).unwrap(), "one");
        confirm(&app);
        assert_eq!(names(&place), clean);
        // A virus scanner can be in the way for longer than the attempts take.
        #[cfg(windows)]
        {
            install(&folder.release("1.2.2", "three"), &app).unwrap();
            let mut options = fs::File::options();
            let old = place.join("My EmuPilot.exe.1.old");
            let open = std::os::windows::fs::OpenOptionsExt::share_mode(options.read(true), 0).open(&old).unwrap();
            assert!(undo(&app).is_err() && is_on_trial(&app));
            check("three");
            drop(open);
            assert_eq!(starting(&app), Start::Failed("1.2.2".into()));
            undo(&app).unwrap();
            check("two");
            assert!(!is_on_trial(&app));
        }
        // A file that was not there before goes away again.
        fs::remove_file(place.join(FILES[0])).unwrap();
        install(&folder.release("1.3.0", "three"), &app).unwrap();
        undo(&app).unwrap();
        clean.retain(|s| *s != FILES[0]);
        assert_eq!(names(&place), clean);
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
