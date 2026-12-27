//! Where the discs and disks of virtual machines come from: files of this computer, links, and the images that Linux
//! distributions offer.
//!
//! Downloads take longer than many programs wait for an answer. So they go on by themselves, and whoever asks again
//! hears how far they are.

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, LazyLock, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail, ensure};
use emupilot_core::cloud::Ready;
use emupilot_core::download::unpack;
use sha2::{Digest, Sha256};

use super::{Call, size};

/// How long an answer may take.
const PATIENCE: Duration = Duration::from_secs(50);
/// When a download ends that nobody asks about any more.
const ABANDONED: Duration = Duration::from_secs(15 * 60);
/// How long the beginning of a file from a link is still of use. Nothing tells whether it became another file.
const FRESH: Duration = Duration::from_secs(60 * 60);

struct Job {
    name: String,
    /// How large it is, roughly, if anybody knows.
    about: Option<u64>,
    done: AtomicU64,
    asked: Mutex<Instant>,
    stopped: AtomicBool,
    end: Mutex<Option<Result<PathBuf, String>>>,
}

static JOBS: LazyLock<Mutex<HashMap<String, Arc<Job>>>> = LazyLock::new(Mutex::default);

fn lock<T>(what: &Mutex<T>) -> MutexGuard<'_, T> {
    what.lock().unwrap_or_else(|e| e.into_inner())
}

impl Job {
    /// Hears how many bytes there are, and says whether somebody still wants the rest.
    fn goes_on(&self, bytes: u64) -> bool {
        self.done.store(bytes, Ordering::Relaxed);
        !self.stopped.load(Ordering::Relaxed) && lock(&self.asked).elapsed() < ABANDONED
    }

    fn progress(&self) -> String {
        let done = self.done.load(Ordering::Relaxed);
        match self.about {
            Some(about) if done < about => {
                format!("Downloading {}: {} of about {}", self.name, size(done), size(about))
            }
            _ => format!("Downloading {}: {}", self.name, size(done)),
        }
    }
}

/// Waits for a download, which begins unless it is under way. `key` tells it apart from others.
fn wait_for(
    call: &Call,
    key: String,
    job: Job,
    work: impl FnOnce(&Job) -> Result<PathBuf> + Send + 'static,
) -> Result<PathBuf> {
    let job = {
        let mut jobs = lock(&JOBS);
        match jobs.get(&key) {
            Some(job) => job.clone(),
            None => {
                let job = Arc::new(job);
                jobs.insert(key.clone(), job.clone());
                let mine = job.clone();
                std::thread::Builder::new().name("download".into()).spawn(move || {
                    let end = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| work(&mine)));
                    let end = end.unwrap_or_else(|_| bail!("It broke off."));
                    *lock(&mine.end) = Some(end.map_err(|e| format!("{e:#}")));
                })?;
                job
            }
        }
    };
    let start = Instant::now();
    let mut told = None::<Instant>;
    loop {
        *lock(&job.asked) = Instant::now();
        let end = lock(&job.end).clone();
        if let Some(end) = end {
            // The next one who asks finds the file, or tries again.
            lock(&JOBS).remove(&key);
            return end.map_err(|e| anyhow::anyhow!("{} could not be downloaded: {e}", job.name));
        }
        if let Err(e) = call.is_wanted() {
            job.stopped.store(true, Ordering::Relaxed);
            return Err(e);
        }
        ensure!(
            start.elapsed() < PATIENCE,
            "{} so far. It goes on by itself. Call this again with the same input to wait for the rest.",
            job.progress()
        );
        if told.is_none_or(|at| at.elapsed() > Duration::from_secs(3)) {
            told = Some(Instant::now());
            call.tell(&job.progress());
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

fn job(name: &str, about: Option<u64>) -> Job {
    Job {
        name: name.to_owned(),
        about,
        done: AtomicU64::new(0),
        asked: Mutex::new(Instant::now()),
        stopped: AtomicBool::new(false),
        end: Mutex::new(None),
    }
}

/// A file that an agent names, or that a link of theirs leads to. `write` when the guest may change it.
pub fn file(call: &Call, text: &str, write: bool) -> Result<PathBuf> {
    let text = text.trim();
    if text.starts_with("https://") {
        return link(call, text);
    }
    ensure!(
        !text.starts_with("http://"),
        "Only https links are used, because anybody on the way could change what comes over http."
    );
    let path = call.local(text, write)?;
    ensure!(path.is_file(), "'{}' does not exist on this computer.", path.display());
    Ok(path)
}

/// What a link leads to. It is downloaded once, and kept.
fn link(call: &Call, link: &str) -> Result<PathBuf> {
    ensure!(!link.contains(|c: char| c.is_whitespace() || c.is_control()), "This is no link: {link}");
    let folder = call.host().images().join("links");
    let name = name_of(link);
    let sum: String = Sha256::digest(link).iter().take(6).map(|b| format!("{b:02x}")).collect();
    let target = folder.join(format!("{sum}-{name}"));
    if target.is_file() {
        return Ok(target);
    }
    let (host, link) = (call.server.host.clone(), link.to_owned());
    wait_for(call, target.to_string_lossy().into_owned(), job(&name, None), move |job| {
        fs::create_dir_all(&folder)?;
        let arrived = target.with_added_extension("new");
        let partial = arrived.with_added_extension("partial");
        let age = fs::metadata(&partial).and_then(|m| m.modified()).ok().and_then(|at| at.elapsed().ok());
        if age.is_none_or(|age| age > FRESH) {
            let _ = fs::remove_file(&partial);
        }
        host.download(&link, &arrived, &|bytes| job.goes_on(bytes))?;
        let result = unpack(&arrived).and_then(|()| check_kind(&arrived));
        if let Err(e) = result {
            let _ = fs::remove_file(&arrived);
            return Err(e);
        }
        fs::rename(&arrived, &target)?;
        Ok(target)
    })
}

/// The image that a distribution offers.
pub fn ready(call: &Call, ready: &'static Ready) -> Result<PathBuf> {
    let (host, folder) = (call.server.host.clone(), call.host().images());
    let key = format!("{} in {}", ready.guest, folder.display());
    wait_for(call, key, job(ready.name, Some(ready.megabytes * 1_000_000)), move |job| {
        let fetch = |link: &str, file: &Path, goes_on: &dyn Fn(u64) -> bool| host.download(link, file, goes_on);
        ready.get(&folder, &fetch, &|bytes| job.goes_on(bytes))
    })
}

/// The last part of a link, as the name of a file. What it was made smaller with is gone by then.
fn name_of(link: &str) -> String {
    let path = link.split(['?', '#']).next().unwrap_or_default().trim_end_matches('/');
    let last = path.rsplit('/').next().unwrap_or_default();
    let last = [".xz", ".gz", ".zst"].iter().find_map(|end| last.strip_suffix(end)).unwrap_or(last);
    let plain = |c: char| if c.is_ascii_alphanumeric() || ".-_".contains(c) { c } else { '_' };
    let name: String = last.chars().map(plain).collect();
    let name = name.trim_start_matches('.');
    if name.is_empty() { "image".into() } else { name[name.len().saturating_sub(80)..].to_owned() }
}

/// Says so when a link led to a page about a file, which happens a lot.
fn check_kind(file: &Path) -> Result<()> {
    use std::io::Read;
    let mut start = Vec::new();
    fs::File::open(file)?.take(512).read_to_end(&mut start).context("Reading what arrived")?;
    let start = String::from_utf8_lossy(&start).trim_start().to_ascii_lowercase();
    ensure!(
        !start.starts_with("<!doctype") && !start.starts_with("<html"),
        "The link leads to a web page and not to a file. Find the link that the page has for the download."
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links_become_names_of_files() {
        assert_eq!(name_of("https://x.org/a/FreeBSD-15.0.qcow2.xz?a=b/c"), "FreeBSD-15.0.qcow2");
        assert_eq!(name_of("https://x.org/a%20b/..%2Fetc/"), "_2Fetc");
        assert_eq!(name_of("https://x.org"), "x.org");
        assert_eq!(name_of("https:///"), "https_");
        assert!(name_of(&format!("https://x/{}", "a".repeat(500))).len() == 80);
    }
}
