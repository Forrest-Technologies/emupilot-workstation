//! Where spaces come from: container images from any registry, and root file systems as archives.

use anyhow::{Result, bail};

/// What a space is made from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Source {
    Image(Reference),
    /// A root file system on a server.
    Link(String),
    /// The same on this device.
    File(std::path::PathBuf),
}

/// The name of a container image, as other programs understand it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Reference {
    pub registry: String,
    pub repository: String,
    /// A tag, or a digest such as `sha256:...`.
    pub version: String,
}

impl Source {
    /// Understands `debian`, `ghcr.io/owner/name:tag`, `https://...` and `/path/to/rootfs.tar.xz`.
    pub fn parse(text: &str) -> Result<Self> {
        let text = text.trim();
        if text.starts_with("https://") {
            return Ok(Self::Link(text.into()));
        }
        if text.starts_with("http://") {
            bail!("Only https links are used, because anybody on the way could change what comes over http.");
        }
        if text.starts_with('/') || text.starts_with("./") {
            return Ok(Self::File(text.into()));
        }
        Reference::parse(text.strip_prefix("docker://").unwrap_or(text)).map(Self::Image)
    }

    /// A short name for a space that is made from it.
    pub fn name(&self) -> String {
        let last = |text: &str| text.rsplit('/').next().unwrap_or(text).to_string();
        let name = match self {
            Self::Image(reference) => last(&reference.repository),
            Self::Link(link) => last(link.split(['?', '#']).next().unwrap_or(link)),
            Self::File(path) => path.file_name().unwrap_or_default().to_string_lossy().into_owned(),
        };
        let name = name.split(".tar").next().unwrap_or(&name).to_lowercase();
        let good = |c: char| if c.is_ascii_alphanumeric() || "-_.".contains(c) { c } else { '-' };
        let name: String = name.chars().map(good).skip_while(|c| !c.is_ascii_alphanumeric()).take(32).collect();
        if name.is_empty() { "linux".into() } else { name }
    }
}

impl Reference {
    pub fn parse(text: &str) -> Result<Self> {
        let (name, digest) = match text.split_once('@') {
            Some((name, digest)) => (name, Some(digest)),
            None => (text, None),
        };
        // A colon in front of the last slash belongs to the port of a registry.
        let (name, tag) = match name.rsplit_once(':') {
            Some((name, tag)) if !tag.contains('/') => (name, Some(tag)),
            _ => (name, None),
        };
        let (registry, repository) = match name.split_once('/') {
            Some((first, rest)) if first.contains(['.', ':']) || first == "localhost" => (first, rest.to_string()),
            Some(_) => ("docker.io", name.to_string()),
            None => ("docker.io", format!("library/{name}")),
        };
        let registry = if registry == "docker.io" { "registry-1.docker.io" } else { registry };
        let version = digest.or(tag).unwrap_or("latest");
        let good = |text: &str, more: &str| {
            !text.is_empty() && text.chars().all(|c| c.is_ascii_alphanumeric() || more.contains(c))
        };
        let parts = repository.split('/').all(|p| good(p, "._-") && p.starts_with(|c: char| c.is_ascii_alphanumeric()));
        let (host, port) = registry.split_once(':').unwrap_or((registry, "443"));
        let host =
            host.starts_with(|c: char| c.is_ascii_alphanumeric()) && good(host, ".-") && port.parse::<u16>().is_ok();
        if !parts || !host || !good(version, "._-:") {
            bail!("'{text}' is not the name of an image. Try one such as debian or ghcr.io/owner/name:tag.");
        }
        Ok(Self { registry: registry.into(), repository, version: version.into() })
    }
}

/// What an image says about how it wants to be used.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Wishes {
    pub env: Vec<String>,
    /// What runs when nobody says otherwise, which is mostly a service or a shell.
    pub command: Vec<String>,
    pub folder: String,
    pub user: String,
}

/// How far a download or an unpacking is.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Progress {
    pub what: &'static str,
    pub done: u64,
    /// Zero when nobody knows.
    pub total: u64,
}

/// Hears of progress, and stops the work by returning `false`.
pub type Listener<'a> = &'a dyn Fn(Progress) -> bool;

#[cfg(any(target_os = "linux", target_os = "android"))]
pub use unix::download;
#[cfg(any(target_os = "linux", target_os = "android"))]
pub(crate) use unix::fetch;

#[cfg(any(target_os = "linux", target_os = "android"))]
mod unix {
    use std::{
        fs::{self, File, OpenOptions},
        io::{BufReader, ErrorKind, Read, Write},
        path::{Path, PathBuf},
        sync::Arc,
        time::Duration,
    };

    use anyhow::{Context, Result, bail, ensure};
    use serde_json::Value;
    use sha2::{Digest, Sha256};
    use ureq::{
        Agent, Body, ResponseExt,
        http::{Response, StatusCode, header},
        tls::{TlsConfig, TlsProvider},
    };

    use super::{Listener, Progress, Reference, Source, Wishes};
    use crate::sys;

    const KINDS: &str = "application/vnd.oci.image.index.v1+json, \
        application/vnd.docker.distribution.manifest.list.v2+json, application/vnd.oci.image.manifest.v1+json, \
        application/vnd.docker.distribution.manifest.v2+json";
    /// How often a download may break off without a single byte more before it is given up.
    const PATIENCE: u32 = 5;

    fn agent() -> Agent {
        // It lacks what protects secrets from the computers of the future. Images are public, and checksums tell whether
        // they are the right ones.
        #[expect(deprecated)]
        let ring = Arc::new(rustls::crypto::ring::default_provider());
        let tls = TlsConfig::builder().provider(TlsProvider::Rustls).unversioned_rustls_crypto_provider(ring).build();
        Agent::config_builder()
            .tls_config(tls)
            .https_only(true)
            .http_status_as_error(false)
            .timeout_connect(Some(Duration::from_secs(30)))
            .timeout_recv_response(Some(Duration::from_secs(60)))
            .timeout_per_read(Some(Duration::from_secs(60)))
            .build()
            .new_agent()
    }

    fn hex(hash: Sha256) -> String {
        hash.finalize().iter().map(|b| format!("{b:02x}")).collect()
    }

    /// The parts of `Bearer realm="...",service="...",scope="..."`.
    fn challenge(header: &str) -> Option<(String, Vec<(String, String)>)> {
        let mut rest = header.strip_prefix("Bearer ").or_else(|| header.strip_prefix("bearer "))?;
        let (mut realm, mut query) = (None, Vec::new());
        while let Some((name, after)) = rest.split_once("=\"") {
            let (value, after) = after.split_once('"')?;
            match name.trim_matches([',', ' ']) {
                "realm" => realm = Some(value.to_string()),
                name => query.push((name.to_string(), value.to_string())),
            }
            rest = after;
        }
        Some((realm?, query))
    }

    struct Registry<'a> {
        agent: Agent,
        image: &'a Reference,
        token: Option<String>,
    }

    impl Registry<'_> {
        fn send(&self, url: &str, from: u64) -> Result<Response<Body>> {
            let mut request = self.agent.get(url).header(header::ACCEPT, KINDS);
            if let Some(token) = &self.token {
                request = request.header(header::AUTHORIZATION, format!("Bearer {token}"));
            }
            if from > 0 {
                request = request.header(header::RANGE, format!("bytes={from}-"));
            }
            let host = url.split('/').nth(2).unwrap_or(url);
            request.call().with_context(|| format!("{host} cannot be reached"))
        }

        /// Asks for something of the image, and for permission first when the registry wants that.
        fn get(&mut self, what: &str, from: u64) -> Result<Response<Body>> {
            let Reference { registry, repository, .. } = self.image;
            let url = format!("https://{registry}/v2/{repository}/{what}");
            let mut answer = self.send(&url, from)?;
            if answer.status() == StatusCode::UNAUTHORIZED {
                let asks = answer.headers().get(header::WWW_AUTHENTICATE).and_then(|h| h.to_str().ok());
                let (realm, query) = asks.and_then(challenge).context("The registry asks for a password.")?;
                let mut permission = self.agent.get(&realm).query_pairs(query).call()?;
                let text = permission.body_mut().read_to_string()?;
                let permission: Value = serde_json::from_str(&text).unwrap_or_default();
                let token = permission["token"].as_str().or(permission["access_token"].as_str());
                self.token = Some(token.context(self.missing())?.to_string());
                answer = self.send(&url, from)?;
            }
            match answer.status() {
                StatusCode::OK | StatusCode::PARTIAL_CONTENT => Ok(answer),
                StatusCode::NOT_FOUND | StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN => bail!(self.missing()),
                StatusCode::TOO_MANY_REQUESTS => bail!("{registry} wants no more downloads for now. Try it later."),
                status => bail!("{registry} answered: {status}"),
            }
        }

        fn missing(&self) -> String {
            let Reference { registry, repository, version } = self.image;
            format!("There is no public image {repository}:{version} on {registry}.")
        }

        /// A small document, which has to be the one that the digest is of.
        fn document(&mut self, what: &str, digest: Option<&str>) -> Result<Value> {
            let text = self.get(what, 0)?.body_mut().read_to_vec()?;
            if let Some(digest) = digest {
                let sum = format!("sha256:{}", hex(Sha256::new_with_prefix(&text)));
                ensure!(sum == digest, "The registry sent something else than what was asked for.");
            }
            serde_json::from_slice(&text).context("The registry sent something that is no image")
        }

        /// The list of layers for this processor.
        fn manifest(&mut self) -> Result<Value> {
            let version = self.image.version.clone();
            let digest = version.contains(':').then_some(&version[..]);
            let manifest = self.document(&format!("manifests/{version}"), digest)?;
            let Some(all) = manifest["manifests"].as_array() else { return Ok(manifest) };
            let fits = |m: &&Value| m["platform"]["os"] == "linux" && m["platform"]["architecture"] == "arm64";
            let digest = all.iter().find(fits).and_then(|m| m["digest"].as_str());
            let Some(digest) = digest else {
                let kinds = all.iter().filter_map(|m| m["platform"]["architecture"].as_str());
                let kinds: std::collections::BTreeSet<_> = kinds.filter(|k| *k != "unknown").collect();
                let kinds = kinds.into_iter().collect::<Vec<_>>().join(", ");
                bail!("This image is only there for other processors ({kinds}), and not for arm64.");
            };
            self.document(&format!("manifests/{digest}"), Some(digest))
        }
    }

    /// Asks for the rest of a file, after the first `from` bytes, and says how long all of it is, or zero if the server
    /// does not say.
    fn rest_of(agent: &Agent, link: &str, from: u64) -> Result<(Response<Body>, u64)> {
        let host = link.split('/').nth(2).unwrap_or(link);
        let ask = |from: u64| {
            let answer = agent.get(link).header(header::RANGE, format!("bytes={from}-")).call();
            answer.with_context(|| format!("{host} cannot be reached"))
        };
        let mut answer = ask(from)?;
        if from > 0 && answer.status() == StatusCode::RANGE_NOT_SATISFIABLE {
            // It became another file, or there is no more of it.
            answer = ask(0)?;
            ensure!(
                answer.status() != StatusCode::PARTIAL_CONTENT,
                "{host} does not send this file from its beginning."
            );
        }
        ensure!(answer.get_uri().scheme_str() == Some("https"), "The link leads away from https.");
        ensure!(answer.status().is_success(), "{host} answered: {}", answer.status());
        let rest = answer.body().content_length().unwrap_or(0);
        let is_part = answer.status() == StatusCode::PARTIAL_CONTENT;
        Ok((answer, rest + if is_part && rest > 0 { from } else { 0 }))
    }

    /// Brings what a link leads to into the file `target`, which only exists afterwards if everything arrived. It goes
    /// on with what an earlier attempt left in `<target>.partial`, and leaves that behind if it does not get to the end.
    /// `goes_on` hears how many bytes there are, and ends it by returning `false`.
    pub fn download(link: &str, target: &Path, goes_on: &dyn Fn(u64) -> bool) -> Result<()> {
        let partial = target.with_added_extension("partial");
        if let Some(folder) = target.parent() {
            fs::create_dir_all(folder)?;
        }
        let (agent, mut length) = (agent(), 0);
        let mut ask = |from: u64| {
            let answer = rest_of(&agent, link, from)?;
            length = answer.1;
            Ok(answer.0)
        };
        save(&partial, 0, &mut ask, goes_on)?;
        ensure!(length == 0 || fs::metadata(&partial)?.len() == length, "The connection broke off. Try it again.");
        Ok(fs::rename(partial, target)?)
    }

    /// Writes everything to `target`, from where an earlier try has stopped. Every try gets the number of bytes that
    /// are there already.
    fn save(
        target: &Path,
        total: u64,
        ask: &mut dyn FnMut(u64) -> Result<Response<Body>>,
        listener: &dyn Fn(u64) -> bool,
    ) -> Result<()> {
        let (mut have, mut tries) = (fs::metadata(target).map_or(0, |m| m.len()), 0);
        let mut piece = vec![0; 1 << 16];
        loop {
            let mut run = || -> Result<bool> {
                let answer = ask(have)?;
                // Not everybody can continue in the middle.
                if have > 0 && answer.status() != StatusCode::PARTIAL_CONTENT {
                    have = 0;
                }
                let mut file = OpenOptions::new().create(true).write(true).truncate(false).open(target)?;
                file.set_len(have)?;
                std::io::Seek::seek(&mut file, std::io::SeekFrom::Start(have))?;
                sys::check_room(target, total.saturating_sub(have))?;
                let mut checked = have;
                let mut body = answer.into_body().into_reader();
                loop {
                    let n = body.read(&mut piece)?;
                    if n == 0 {
                        ensure!(total == 0 || have >= total, "The connection broke off.");
                        return Ok(true);
                    }
                    file.write_all(&piece[..n])?;
                    have += n as u64;
                    if total > 0 && have > total {
                        have = 0;
                        bail!("The server sends more than it said.");
                    }
                    if have - checked > 16 << 20 {
                        sys::check_room(target, 0)?;
                        checked = have;
                    }
                    tries = 0;
                    if !listener(have) {
                        return Ok(false);
                    }
                }
            };
            match run() {
                Ok(true) => return Ok(()),
                Ok(false) => bail!("Cancelled."),
                // Nothing of it has arrived, so this is no matter of the connection.
                Err(e) if have == 0 => return Err(e),
                Err(e) if e.downcast_ref::<std::io::Error>().is_some_and(|e| e.kind() == ErrorKind::StorageFull) => {
                    return Err(e);
                }
                Err(e) => {
                    tries += 1;
                    if tries >= PATIENCE {
                        return Err(e);
                    }
                    std::thread::sleep(Duration::from_secs(1 << tries));
                }
            }
        }
    }

    fn check(file: &Path, digest: &str) -> Result<()> {
        let (mut hash, mut piece) = (Sha256::new(), vec![0; 1 << 16]);
        let mut file = File::open(file)?;
        loop {
            match file.read(&mut piece)? {
                0 => break,
                n => hash.update(&piece[..n]),
            }
        }
        ensure!(format!("sha256:{}", hex(hash)) == digest, "The download is damaged. Try it again.");
        Ok(())
    }

    /// Gets the parts of a root file system, lowest first, into the folder `to`.
    pub(crate) fn fetch(source: &Source, to: &Path, listener: Listener) -> Result<(Vec<PathBuf>, Wishes)> {
        const WHAT: &str = "Downloading";
        fs::create_dir_all(to)?;
        let image = match source {
            Source::File(path) => return Ok((vec![path.clone()], Wishes::default())),
            Source::Link(link) => {
                let (agent, target) = (agent(), to.join("archive"));
                let total = std::cell::Cell::new(0);
                let mut ask = |from: u64| {
                    let (answer, length) = rest_of(&agent, link, from)?;
                    total.set(length);
                    Ok(answer)
                };
                let listener = |done| listener(Progress { what: WHAT, done, total: total.get() });
                save(&target, 0, &mut ask, &listener)?;
                return Ok((vec![target], Wishes::default()));
            }
            Source::Image(image) => image,
        };
        let mut registry = Registry { agent: agent(), image, token: None };
        let manifest = registry.manifest()?;
        let config = manifest["config"]["digest"].as_str().context("The registry sent something that is no image")?;
        let config = registry.document(&format!("blobs/{config}"), Some(config))?;
        if let Some(other) = config["architecture"].as_str().filter(|a| *a != "arm64") {
            bail!("This image is for {other} processors, and not for arm64.");
        }
        let layers = manifest["layers"].as_array().context("This image has no layers.")?;
        let size = |layer: &Value| layer["size"].as_u64().unwrap_or(0);
        let total = layers.iter().map(size).sum();
        let (mut files, mut before) = (Vec::new(), 0);
        for layer in layers {
            let digest = layer["digest"].as_str().context("This image has a layer without a name.")?;
            let sum =
                digest.strip_prefix("sha256:").filter(|s| s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit()));
            let target = to.join(sum.context("This image uses a checksum that is not known here.")?);
            if !files.contains(&target) {
                let blob = format!("blobs/{digest}");
                let listener = |done| listener(Progress { what: WHAT, done: before + done, total });
                save(&target, size(layer), &mut |from| registry.get(&blob, from), &listener)?;
                check(&target, digest)?;
            }
            before += size(layer);
            files.push(target);
        }
        let config = &config["config"];
        let texts = |value: &Value| -> Vec<String> {
            value.as_array().into_iter().flatten().filter_map(|v| v.as_str().map(String::from)).collect()
        };
        let text = |value: &Value| value.as_str().unwrap_or_default().to_string();
        let command = [texts(&config["Entrypoint"]), texts(&config["Cmd"])].concat();
        let (folder, user) = (text(&config["WorkingDir"]), text(&config["User"]));
        Ok((files, Wishes { env: texts(&config["Env"]), command, folder, user }))
    }

    /// Reads one Zstandard frame after the other, which the library does not do.
    struct Frames<R: Read> {
        decoder: Option<ruzstd::decoding::StreamingDecoder<BufReader<R>, ruzstd::decoding::FrameDecoder>>,
    }

    impl<R: Read> Frames<R> {
        /// The next frame with something in it, if there is one.
        fn next(mut from: BufReader<R>) -> std::io::Result<Option<Self>> {
            use std::io::{BufRead, Error};
            while let head = from.fill_buf()?
                && !head.is_empty()
            {
                // Frames that are to be skipped say how long they are after their first four bytes.
                if head.len() >= 8 && head[1..4] == [0x2a, 0x4d, 0x18] && head[0] & 0xf0 == 0x50 {
                    let length = u32::from_le_bytes(head[4..8].try_into().unwrap());
                    std::io::copy(&mut (&mut from).take(u64::from(length) + 8), &mut std::io::sink())?;
                    continue;
                }
                let decoder = ruzstd::decoding::StreamingDecoder::new(from).map_err(Error::other)?;
                return Ok(Some(Self { decoder: Some(decoder) }));
            }
            Ok(None)
        }
    }

    impl<R: Read> Read for Frames<R> {
        fn read(&mut self, to: &mut [u8]) -> std::io::Result<usize> {
            while let Some(decoder) = &mut self.decoder {
                let n = decoder.read(to)?;
                if n > 0 || to.is_empty() {
                    return Ok(n);
                }
                let from = self.decoder.take().unwrap().into_inner();
                self.decoder = Self::next(from)?.and_then(|frames| frames.decoder);
            }
            Ok(0)
        }
    }

    /// What is in an archive, whatever it was made smaller with.
    pub(crate) fn unpacked<'a>(from: impl Read + 'a) -> Result<Box<dyn Read + 'a>> {
        use std::io::BufRead;
        // Enough for the systems there are. More would be an attempt to use up the memory.
        const MEMORY: u32 = 1 << 17;
        let mut from = BufReader::with_capacity(1 << 16, from);
        let head = from.fill_buf()?;
        Ok(match head {
            [0x1f, 0x8b, ..] => Box::new(flate2::bufread::MultiGzDecoder::new(from)),
            [0x28, 0xb5, 0x2f, 0xfd, ..] | [0x50..=0x5f, 0x2a, 0x4d, 0x18, ..] => {
                Box::new(Frames::next(from)?.context("The archive is empty.")?)
            }
            [0xfd, b'7', b'z', b'X', b'Z', ..] => Box::new(lzma_rust2::XzReader::new_mem_limit(from, true, MEMORY)),
            _ => Box::new(from),
        })
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn registries_say_who_gives_permission() {
            let header = r#"Bearer realm="https://auth.docker.io/token",service="registry.docker.io",scope="repository:library/alpine:pull""#;
            let (realm, query) = challenge(header).unwrap();
            assert_eq!(realm, "https://auth.docker.io/token");
            let pair = |a: &str, b: &str| (a.to_string(), b.to_string());
            let expected = [pair("service", "registry.docker.io"), pair("scope", "repository:library/alpine:pull")];
            assert_eq!(query, expected);
            assert_eq!(challenge("Basic realm=\"x\""), None);
        }

        #[test]
        fn archives_are_read_whatever_packed_them() {
            let text = b"the same text again and again ".repeat(5000);
            let read = |packed: Vec<u8>| {
                let mut all = Vec::new();
                unpacked(&packed[..]).unwrap().read_to_end(&mut all).unwrap();
                all
            };
            assert_eq!(read(text.clone()), text);
            let mut gzip = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
            gzip.write_all(&text).unwrap();
            let gzip = gzip.finish().unwrap();
            assert_eq!(read([&gzip[..], &gzip].concat()), text.repeat(2));
            let zstd = ruzstd::encoding::compress_to_vec(&text[..], ruzstd::encoding::CompressionLevel::Fastest);
            let skipped = [&[0x51, 0x2a, 0x4d, 0x18, 3, 0, 0, 0][..], b"abc"].concat();
            assert_eq!(read([&skipped[..], &zstd, &skipped, &zstd, &skipped].concat()), text.repeat(2));
        }
    }
}

#[cfg(any(target_os = "linux", target_os = "android"))]
pub(crate) use unix::unpacked;

#[cfg(test)]
mod tests {
    use super::*;

    fn image(registry: &str, repository: &str, version: &str) -> Source {
        Source::Image(Reference { registry: registry.into(), repository: repository.into(), version: version.into() })
    }

    #[test]
    fn images_have_the_names_that_everybody_uses() {
        let parse = |text| Source::parse(text).unwrap();
        let hub = "registry-1.docker.io";
        assert_eq!(parse("debian"), image(hub, "library/debian", "latest"));
        assert_eq!(parse(" ubuntu:24.04 "), image(hub, "library/ubuntu", "24.04"));
        assert_eq!(parse("docker.io/kalilinux/kali-rolling"), image(hub, "kalilinux/kali-rolling", "latest"));
        assert_eq!(parse("ghcr.io/a/b/c:1"), image("ghcr.io", "a/b/c", "1"));
        assert_eq!(parse("localhost:5000/x"), image("localhost:5000", "x", "latest"));
        assert_eq!(parse("quay.io/fedora/fedora@sha256:ab"), image("quay.io", "fedora/fedora", "sha256:ab"));
        assert_eq!(parse("/sdcard/a.tar.xz"), Source::File("/sdcard/a.tar.xz".into()));
        for bad in ["", "a b", "http://x/y.tar", "../x", "a//b", "a:b:c/d", "ghcr.io/a?b"] {
            assert!(Source::parse(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn spaces_get_short_names() {
        let name = |text| Source::parse(text).unwrap().name();
        assert_eq!(name("ghcr.io/void-linux/void-glibc-full:latest"), "void-glibc-full");
        assert_eq!(name("https://x.org/os/ArchLinuxARM-aarch64-latest.tar.gz?a=b/c"), "archlinuxarm-aarch64-latest");
        assert_eq!(name("/sdcard/My System.tar.xz"), "my-system");
        assert_eq!(name("/sdcard/.tar"), "linux");
    }
}
