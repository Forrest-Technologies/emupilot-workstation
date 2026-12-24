//! Files in a clipboard that two computers share.
//!
//! Copying tells the other side only what there is. The contents are read when somebody pastes, which can be much
//! later or never.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::disk::seconds;
use crate::is_plain_name;

/// Files and folders in one copy. Whoever has more is better off with a shared folder.
pub const MAX_FILES: usize = 10_000;
/// Windows has room for this many characters in the list a program pastes from, one of them for the end.
const MAX_NAME: usize = 259;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CopiedFiles {
    /// Names this copy when its files are read from the host.
    #[serde(default)]
    pub offer: u64,
    /// Folders come before what is in them.
    pub files: Vec<CopiedFile>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CopiedFile {
    /// Below the place it is pasted to, with `/` between folders.
    pub name: String,
    pub folder: bool,
    pub size: u64,
    /// Seconds since the Unix epoch.
    pub modified: i64,
    /// Where it is on the side that offers it. The guest says, so that the host can read it there. The host keeps this
    /// to itself.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub path: String,
}

impl CopiedFiles {
    /// Reads what the other side sent. Names that could end up anywhere else than below the chosen place, or that
    /// Windows cannot use, make the whole list unusable.
    pub fn parse(payload: &[u8]) -> Option<Self> {
        let list: Self = serde_json::from_slice(payload).ok()?;
        let usable = |f: &CopiedFile| f.name.encode_utf16().count() <= MAX_NAME && f.name.split('/').all(is_plain_name);
        let fine = !list.files.is_empty() && list.files.len() <= MAX_FILES && list.files.iter().all(usable);
        fine.then_some(list)
    }

    /// What was copied, without what is in the folders.
    pub fn top(&self) -> impl Iterator<Item = &CopiedFile> {
        self.files.iter().filter(|f| !f.name.contains('/'))
    }
}

/// Describes files, and folders with everything in them. Links are left out, because they could lead anywhere.
pub fn gather(paths: &[PathBuf]) -> io::Result<Vec<CopiedFile>> {
    let mut found = Vec::new();
    for path in paths {
        let name = path.file_name().map(|n| n.to_string_lossy().into_owned());
        let name = name.ok_or_else(|| io::Error::other("A whole drive cannot be copied this way."))?;
        // What the user has chosen counts, even if it is a link.
        walk(path, name, &fs::metadata(path)?, &mut found)?;
    }
    Ok(found)
}

fn walk(path: &Path, name: String, about: &fs::Metadata, found: &mut Vec<CopiedFile>) -> io::Result<()> {
    if found.len() >= MAX_FILES {
        return Err(io::Error::other(format!("These are more than {MAX_FILES} files.")));
    }
    if name.encode_utf16().count() > MAX_NAME {
        return Err(io::Error::other(format!("The path of '{name}' is too long.")));
    }
    let folder = about.is_dir();
    found.push(CopiedFile {
        name: name.clone(),
        folder,
        size: if folder { 0 } else { about.len() },
        modified: seconds(about.modified()),
        path: path.to_string_lossy().into_owned(),
    });
    if !folder {
        return Ok(());
    }
    let mut items = fs::read_dir(path)?.collect::<io::Result<Vec<_>>>()?;
    items.sort_by_key(fs::DirEntry::file_name);
    for item in items {
        let about = item.metadata()?;
        if !about.is_symlink() {
            walk(&item.path(), format!("{name}/{}", item.file_name().to_string_lossy()), &about, found)?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn folders_come_with_everything_in_them() {
        let root = std::env::temp_dir().join(format!("ftp-copied-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(root.join("a/b/empty")).unwrap();
        fs::write(root.join("a/b/two.txt"), "22").unwrap();
        fs::write(root.join("one.txt"), "1").unwrap();
        let files = gather(&[root.join("one.txt"), root.join("a")]).unwrap();
        let short: Vec<_> = files.iter().map(|f| (f.name.as_str(), f.folder, f.size)).collect();
        assert_eq!(
            short,
            [
                ("one.txt", false, 1),
                ("a", true, 0),
                ("a/b", true, 0),
                ("a/b/empty", true, 0),
                ("a/b/two.txt", false, 2)
            ]
        );
        assert_eq!(fs::read(&files[4].path).unwrap(), b"22");
        let list = CopiedFiles { offer: 7, files };
        let read = CopiedFiles::parse(&serde_json::to_vec(&list).unwrap()).unwrap();
        assert_eq!(read, list);
        assert_eq!(read.top().map(|f| f.name.as_str()).collect::<Vec<_>>(), ["one.txt", "a"]);
        assert!(gather(&[root.join("missing")]).is_err());
        assert!(gather(&[root.ancestors().last().unwrap().to_owned()]).is_err());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn names_cannot_lead_anywhere_else() {
        let parse = |name: &str| {
            let list = serde_json::json!({ "files": [{ "name": name, "folder": false, "size": 1, "modified": 0 }] });
            CopiedFiles::parse(list.to_string().as_bytes())
        };
        assert_eq!(parse("a/b.txt").unwrap().offer, 0);
        for name in ["", "/a", "../a", "a/../../b", "a//b", r"a\b", "C:/a", "a/b:c", "a/NUL.txt", "a/", "a. /b"] {
            assert!(parse(name).is_none(), "{name}");
        }
        assert!(parse(&"abcdefg/".repeat(40)[..300]).is_none());
        assert!(CopiedFiles::parse(br#"{"files":[]}"#).is_none());
    }
}
