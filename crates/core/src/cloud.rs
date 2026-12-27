//! Systems that are installed already: the images that Linux distributions make for clouds. One is ready within minutes,
//! once it knows who its user is.
//!
//! They come from the distributions themselves, and only what has the checksum they publish is used.

use std::fs::{self, File};
use std::io::Read;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail, ensure};
use serde_json::Value;
use sha2::{Digest, Sha256, Sha512};

use crate::catalog::{GUESTS, Guest};

/// Where a distribution keeps its images.
#[derive(Debug, Clone, Copy)]
enum Place {
    /// Always the same link leads to the current one, and the checksum is in a list.
    Fixed { link: &'static str, sums: &'static str },
    /// The newest one in a folder, whose name starts and ends like this. Its checksum has the same name with `.sha512`.
    Newest { folder: &'static str, start: &'static str, end: &'static str },
    /// The list that Fedora has of all its releases.
    Fedora { arch: &'static str },
}

/// A system that can be had without installing it.
#[derive(Debug, Clone, Copy)]
pub struct Ready {
    /// Identifier from [`crate::catalog`].
    pub guest: &'static str,
    pub name: &'static str,
    /// Roughly how large the download is, in MB.
    pub megabytes: u64,
    place: Place,
}

const fn ready(guest: &'static str, name: &'static str, megabytes: u64, place: Place) -> Ready {
    Ready { guest, name, megabytes, place }
}

pub const READY: &[Ready] = &[
    ready(
        "debian-arm64",
        "Debian 13",
        430,
        Place::Fixed {
            link: "https://cloud.debian.org/images/cloud/trixie/latest/debian-13-generic-arm64.qcow2",
            sums: "https://cloud.debian.org/images/cloud/trixie/latest/SHA512SUMS",
        },
    ),
    ready(
        "ubuntu-arm64",
        "Ubuntu 26.04 LTS",
        930,
        Place::Fixed {
            link: "https://cloud-images.ubuntu.com/resolute/current/resolute-server-cloudimg-arm64.img",
            sums: "https://cloud-images.ubuntu.com/resolute/current/SHA256SUMS",
        },
    ),
    ready("fedora-arm64", "Fedora", 600, Place::Fedora { arch: "aarch64" }),
    ready(
        "rhel-arm64",
        "AlmaLinux 10 (RHEL compatible)",
        460,
        Place::Fixed {
            link: "https://repo.almalinux.org/almalinux/10/cloud/aarch64/images/AlmaLinux-10-GenericCloud-latest.aarch64.qcow2",
            sums: "https://repo.almalinux.org/almalinux/10/cloud/aarch64/images/CHECKSUM",
        },
    ),
    ready(
        "opensuse-arm64",
        "openSUSE Tumbleweed",
        290,
        Place::Fixed {
            link: "https://download.opensuse.org/ports/aarch64/tumbleweed/appliances/openSUSE-Tumbleweed-Minimal-VM.aarch64-Cloud.qcow2",
            sums: "https://download.opensuse.org/ports/aarch64/tumbleweed/appliances/openSUSE-Tumbleweed-Minimal-VM.aarch64-Cloud.qcow2.sha256",
        },
    ),
    ready(
        "alpine-arm64",
        "Alpine Linux",
        210,
        Place::Newest { folder: ALPINE, start: "alpine-", end: "-aarch64-cloudinit-r0.qcow2" },
    ),
    ready(
        "debian-x64",
        "Debian 13",
        430,
        Place::Fixed {
            link: "https://cloud.debian.org/images/cloud/trixie/latest/debian-13-generic-amd64.qcow2",
            sums: "https://cloud.debian.org/images/cloud/trixie/latest/SHA512SUMS",
        },
    ),
    ready(
        "ubuntu-x64",
        "Ubuntu 26.04 LTS",
        930,
        Place::Fixed {
            link: "https://cloud-images.ubuntu.com/resolute/current/resolute-server-cloudimg-amd64.img",
            sums: "https://cloud-images.ubuntu.com/resolute/current/SHA256SUMS",
        },
    ),
    ready("fedora-x64", "Fedora", 610, Place::Fedora { arch: "x86_64" }),
    ready(
        "rhel-x64",
        "AlmaLinux 10 (RHEL compatible)",
        520,
        Place::Fixed {
            link: "https://repo.almalinux.org/almalinux/10/cloud/x86_64/images/AlmaLinux-10-GenericCloud-latest.x86_64.qcow2",
            sums: "https://repo.almalinux.org/almalinux/10/cloud/x86_64/images/CHECKSUM",
        },
    ),
    ready(
        "opensuse-x64",
        "openSUSE Tumbleweed",
        320,
        Place::Fixed {
            link: "https://download.opensuse.org/tumbleweed/appliances/openSUSE-Tumbleweed-Minimal-VM.x86_64-Cloud.qcow2",
            sums: "https://download.opensuse.org/tumbleweed/appliances/openSUSE-Tumbleweed-Minimal-VM.x86_64-Cloud.qcow2.sha256",
        },
    ),
    ready(
        "arch-x64",
        "Arch Linux",
        570,
        Place::Fixed {
            link: "https://geo.mirror.pkgbuild.com/images/latest/Arch-Linux-x86_64-cloudimg.qcow2",
            sums: "https://geo.mirror.pkgbuild.com/images/latest/Arch-Linux-x86_64-cloudimg.qcow2.SHA256",
        },
    ),
    ready(
        "alpine-x64",
        "Alpine Linux",
        160,
        Place::Newest { folder: ALPINE, start: "alpine-", end: "-x86_64-cloudinit-r0.qcow2" },
    ),
];

const ALPINE: &str = "https://dl-cdn.alpinelinux.org/alpine/latest-stable/releases/cloud/";
const FEDORA: &str = "https://fedoraproject.org/releases.json";

/// Brings what a link leads to into a file, going on with what is already in `<file>.partial`. The last one hears how
/// many bytes there are and ends it by returning `false`.
pub type Fetch<'a> = &'a dyn Fn(&str, &Path, &dyn Fn(u64) -> bool) -> Result<()>;

/// The current image of a distribution, as it describes it.
#[derive(Debug, PartialEq)]
struct Current {
    link: String,
    /// SHA-256 or SHA-512, in small letters.
    digest: String,
}

pub fn of(guest: &str) -> Option<&'static Ready> {
    READY.iter().find(|r| r.guest == guest)
}

impl Ready {
    pub fn system(&self) -> &'static Guest {
        GUESTS.iter().find(|g| g.id == self.guest).expect("every one is for a guest of the catalog")
    }

    /// The file of the image in `folder`, after downloading it unless the current one is there. Without a connection,
    /// one from before does as well.
    pub fn get(&self, folder: &Path, fetch: Fetch, goes_on: &dyn Fn(u64) -> bool) -> Result<PathBuf> {
        fs::create_dir_all(folder)?;
        let current = match self.current(folder, fetch) {
            Ok(current) => current,
            Err(e) => match self.kept(folder).pop() {
                Some(older) => return Ok(older),
                None => return Err(e.context(format!("Looking for {} did not work", self.name))),
            },
        };
        let file = folder.join(format!("{}-{}.qcow2", self.guest, &current.digest[..16]));
        if file.is_file() {
            return Ok(file);
        }
        let arrived = folder.join(format!("{}-{}.new", self.guest, &current.digest[..16]));
        fetch(&current.link, &arrived, goes_on)?;
        if let Err(e) = check(&arrived, &current.digest) {
            let _ = fs::remove_file(&arrived);
            return Err(e);
        }
        // Machines have copies, so nobody needs the earlier ones.
        let before = self.kept(folder);
        fs::rename(&arrived, &file)?;
        before.iter().for_each(|old| drop(fs::remove_file(old)));
        Ok(file)
    }

    /// The images of this system in a folder, the newest one last.
    fn kept(&self, folder: &Path) -> Vec<PathBuf> {
        let start = format!("{}-", self.guest);
        let is_one = |path: &PathBuf| {
            let name = path.file_name().unwrap_or_default().to_string_lossy();
            name.strip_prefix(&start).and_then(|rest| rest.strip_suffix(".qcow2")).is_some_and(is_hex)
        };
        let entries = fs::read_dir(folder).into_iter().flatten().flatten();
        let mut all: Vec<_> = entries.map(|e| e.path()).filter(is_one).collect();
        all.sort_by_key(|path| fs::metadata(path).and_then(|m| m.modified()).ok());
        all
    }

    /// Asks the distribution which one is current.
    fn current(&self, folder: &Path, fetch: Fetch) -> Result<Current> {
        let read = |link: &str| -> Result<String> {
            /// Lists are far smaller. Anything larger is something else.
            const MOST: u64 = 4 << 20;
            let file = folder.join(format!("{}.list", uuid::Uuid::new_v4()));
            let result = fetch(link, &file, &|bytes| bytes <= MOST).and_then(|()| Ok(fs::read_to_string(&file)?));
            let _ = fs::remove_file(&file);
            let _ = fs::remove_file(file.with_added_extension("partial"));
            result
        };
        match self.place {
            Place::Fixed { link, sums } => {
                let name = link.rsplit('/').next().unwrap_or_default();
                let digest = digest_in(&read(sums)?, name)?;
                Ok(Current { link: link.into(), digest })
            }
            Place::Newest { folder, start, end } => {
                let name = newest(&read(folder)?, start, end)?;
                let link = format!("{folder}{name}");
                let digest = digest_in(&read(&format!("{link}.sha512"))?, &name)?;
                Ok(Current { link, digest })
            }
            Place::Fedora { arch } => fedora(&read(FEDORA)?, arch),
        }
    }
}

fn is_hex(text: &str) -> bool {
    !text.is_empty() && text.bytes().all(|b| b.is_ascii_hexdigit())
}

/// The checksum of a file in a list with lines like `<sum>  <name>`, or in one that is about that file alone.
fn digest_in(list: &str, name: &str) -> Result<String> {
    let entry = |line: &str| {
        let mut words = line.split_whitespace();
        let sum = words.next().filter(|s| matches!(s.len(), 64 | 128) && is_hex(s))?;
        let about = words.next().map(|n| n.trim_start_matches('*').rsplit('/').next().unwrap_or_default());
        Some((sum.to_ascii_lowercase(), about.unwrap_or(name).to_owned()))
    };
    let found = list.lines().filter_map(entry).find(|(_, about)| about == name);
    Ok(found.with_context(|| format!("The list of checksums says nothing about {name}"))?.0)
}

/// The numbers in a name, to compare versions by.
fn numbers(name: &str) -> Vec<u64> {
    name.split(|c: char| !c.is_ascii_digit()).filter_map(|n| n.parse().ok()).collect()
}

/// The name of the newest file on the page a web server makes for a folder.
fn newest(page: &str, start: &str, end: &str) -> Result<String> {
    let names = page.split("href=\"").skip(1).filter_map(|rest| rest.split('"').next());
    let version = |name: &str| name.strip_prefix(start)?.strip_suffix(end).map(str::to_owned);
    // What comes from there becomes part of a link.
    let is_version = |v: &str| v.bytes().all(|b| b.is_ascii_digit() || b == b'.');
    let fitting = names.filter(|name| version(name).is_some_and(|v| is_version(&v)));
    Ok(fitting.max_by_key(|name| numbers(name)).context("There is no image in the folder of the distribution")?.into())
}

fn fedora(list: &str, arch: &str) -> Result<Current> {
    let all: Vec<Value> = serde_json::from_str(list).context("The list of Fedora's releases cannot be read")?;
    let text = |entry: &Value, key: &str| entry[key].as_str().unwrap_or_default().to_owned();
    let is_one = |entry: &&Value| {
        let link = text(entry, "link");
        text(entry, "arch") == arch && link.contains("/Fedora-Cloud-Base-Generic-") && link.ends_with(".qcow2")
    };
    // A test version has a word after its number.
    let version = |entry: &Value| text(entry, "version").parse::<u32>().ok();
    let found = all.iter().filter(is_one).filter_map(|e| Some((version(e)?, e))).max_by_key(|(version, _)| *version);
    let (_, entry) = found.context("The list of Fedora's releases has no image for this processor")?;
    let (link, digest) = (text(entry, "link"), text(entry, "sha256").to_ascii_lowercase());
    ensure!(link.starts_with("https://") && digest.len() == 64 && is_hex(&digest), "Fedora's list is not understood");
    Ok(Current { link, digest })
}

fn sum_of<D: Digest>(file: &Path) -> Result<String> {
    let (mut file, mut hash, mut piece) = (File::open(file)?, D::new(), vec![0; 1 << 20]);
    loop {
        match file.read(&mut piece)? {
            0 => return Ok(hash.finalize().iter().map(|b| format!("{b:02x}")).collect()),
            n => hash.update(&piece[..n]),
        }
    }
}

fn check(file: &Path, digest: &str) -> Result<()> {
    let sum = if digest.len() == 64 { sum_of::<Sha256>(file)? } else { sum_of::<Sha512>(file)? };
    if sum != digest {
        bail!("The download is damaged, or not what the distribution made. It was deleted. Try it again.");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    #[test]
    fn every_system_is_for_a_guest_that_can_have_a_user() {
        for (i, ready) in READY.iter().enumerate() {
            assert_eq!(ready.system().family, crate::catalog::Family::Linux, "{}", ready.guest);
            assert!(READY[i + 1..].iter().all(|other| other.guest != ready.guest), "{} is there twice", ready.guest);
        }
        assert!(of("debian-arm64").is_some() && of("windows11-arm64").is_none());
    }

    #[test]
    fn lists_of_checksums_are_understood() {
        let (a, b) = ("a".repeat(64), "B".repeat(128));
        let list = format!("# made today\n{a} *one.img\n{b}  ./folder/two.qcow2\n");
        assert_eq!(digest_in(&list, "one.img").unwrap(), a);
        assert_eq!(digest_in(&list, "two.qcow2").unwrap(), "b".repeat(128));
        assert!(digest_in(&list, "three").is_err());
        assert_eq!(digest_in(&format!("{a}\n"), "whatever").unwrap(), a, "a list about one file needs no name");
    }

    #[test]
    fn the_newest_one_is_found() {
        let page = r#"<a href="../">..</a> <a href="alpine-3.9.10-aarch64-x.qcow2">…</a>
            <a href="alpine-3.25.1-aarch64-x.qcow2">…</a> <a href="alpine-3.25.0-aarch64-x.qcow2">…</a>
            <a href="alpine-9/../../evil-aarch64-x.qcow2">…</a> <a href="alpine-4.0.0-x86_64-x.qcow2">…</a>"#;
        assert_eq!(newest(page, "alpine-", "-aarch64-x.qcow2").unwrap(), "alpine-3.25.1-aarch64-x.qcow2");
        assert!(newest(page, "alpine-", "-riscv64-x.qcow2").is_err());
        let link = |n: &str| format!("https://x/Fedora-Cloud-Base-Generic-{n}.qcow2");
        let entry = |version: &str, sum: char| {
            let sum = sum.to_string().repeat(64);
            serde_json::json!({ "version": version, "arch": "aarch64", "link": link(version), "sha256": sum })
        };
        let list = Value::from(vec![entry("9", 'a'), entry("46 Beta", 'b'), entry("45", 'c'), entry("44", 'd')]);
        let found = fedora(&list.to_string(), "aarch64").unwrap();
        assert_eq!(found, Current { link: link("45"), digest: "c".repeat(64) });
        assert!(fedora(&list.to_string(), "x86_64").is_err());
    }

    #[test]
    fn an_image_is_checked_kept_and_replaced() {
        let folder = std::env::temp_dir().join(format!("emupilot-cloud-{}", uuid::Uuid::new_v4()));
        let sum = |bytes: &[u8]| Sha256::digest(bytes).iter().map(|b| format!("{b:02x}")).collect::<String>();
        let site = RefCell::new((b"first".to_vec(), sum(b"first"), true));
        let asked = RefCell::new(Vec::new());
        let fetch = |link: &str, file: &Path, _: &dyn Fn(u64) -> bool| -> Result<()> {
            let site = site.borrow();
            ensure!(site.2, "no connection");
            asked.borrow_mut().push(link.rsplit('/').next().unwrap().to_owned());
            let list = format!("{}  Arch-Linux-x86_64-cloudimg.qcow2\n", site.1);
            Ok(fs::write(file, if link.ends_with("SHA256") { list.as_bytes() } else { &site.0 })?)
        };
        let get = || of("arch-x64").unwrap().get(&folder, &fetch, &|_| true);
        let first = get().unwrap();
        assert_eq!(fs::read(&first).unwrap(), b"first");
        assert_eq!(get().unwrap(), first);
        assert_eq!(asked.borrow().iter().filter(|name| name.ends_with(".qcow2")).count(), 1, "{:?}", asked.borrow());

        *site.borrow_mut() = (b"changed on the way".to_vec(), sum(b"second"), true);
        assert!(get().unwrap_err().to_string().contains("damaged"));
        assert!(first.is_file(), "the one that works stays");
        site.borrow_mut().0 = b"second".to_vec();
        let second = get().unwrap();
        assert!(second != first && !first.exists());
        site.borrow_mut().2 = false;
        assert_eq!(get().unwrap(), second, "without a connection, the one from before does");
        fs::remove_file(second).unwrap();
        assert!(get().is_err());
        assert_eq!(fs::read_dir(&folder).unwrap().count(), 0, "nothing is left behind");
        fs::remove_dir(folder).unwrap();
    }

    /// Asks every distribution. Run it before a release, because they move their files now and then.
    #[test]
    #[ignore = "needs a connection"]
    fn all_of_them_are_still_there() {
        let folder = std::env::temp_dir().join(format!("emupilot-cloud-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&folder).unwrap();
        for ready in READY {
            let current = ready.current(&folder, &crate::download::resume).unwrap_or_else(|e| {
                panic!("{}: {e:#}", ready.guest);
            });
            // The beginning says whether it is one. The rest is not needed.
            let file = folder.join("image");
            let _ = crate::download::resume(&current.link, &file, &|bytes| bytes < 1 << 20);
            let start = fs::read(file.with_added_extension("partial")).or_else(|_| fs::read(&file)).unwrap();
            assert_eq!(&start[..4], b"QFI\xfb", "{} is no qcow2 image", current.link);
            println!("{}: {}", ready.guest, current.link);
            fs::remove_dir_all(&folder).unwrap();
            fs::create_dir_all(&folder).unwrap();
        }
        fs::remove_dir_all(folder).unwrap();
    }
}
