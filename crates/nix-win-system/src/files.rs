use std::collections::BTreeMap;
use std::io::ErrorKind::{DirectoryNotEmpty, NotFound};
use std::io::Write;
use std::os::windows::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context, Result, bail};

use crate::shortcut::{self, Link, saved_form};

pub trait Files: Send + Sync {
    /// The bytes of a file, or `None` when it isn't there.
    fn read(&self, path: &Path) -> Result<Option<Vec<u8>>>;
    /// Write a file, making the folders above it where they are missing.
    fn write(&self, path: &Path, bytes: &[u8]) -> Result<()>;
    /// Delete a file. One that isn't there is fine.
    fn remove(&self, path: &Path) -> Result<()>;
    /// When a file was last written, as a FILETIME, or `None` when it isn't there.
    fn written_at(&self, path: &Path) -> Result<Option<u64>>;
    /// Move that time on by the smallest step, which is 100 nanoseconds.
    fn make_newer(&self, path: &Path) -> Result<()>;
    fn is_file(&self, path: &Path) -> Result<bool>;
    fn is_folder(&self, path: &Path) -> Result<bool>;
    /// Every file below a folder, by its path below that folder.
    fn list(&self, folder: &Path) -> Result<BTreeMap<PathBuf, Vec<u8>>>;
    /// Delete a folder without files and folders. Any other stays.
    fn remove_folder_if_empty(&self, folder: &Path) -> Result<()>;
    /// What a shortcut says, or `None` for a file that is no shortcut.
    fn read_link(&self, path: &Path) -> Result<Option<Link>>;
    /// Write a shortcut, in place of a file that is there.
    fn write_link(&self, path: &Path, link: &Link) -> Result<()>;
}

pub(crate) fn missing_folders(files: &dyn Files, path: &Path) -> Result<Vec<PathBuf>> {
    let mut missing = Vec::new();
    for folder in path.ancestors().skip(1) {
        if folder.parent().is_none() || files.is_folder(folder)? {
            break;
        }
        missing.insert(0, folder.to_path_buf());
    }
    Ok(missing)
}

fn id(path: &Path) -> PathBuf {
    saved_form(&path.display().to_string())
        .to_lowercase()
        .into()
}

fn is_above(folder: &Path, file: &Path) -> bool {
    let (folder, file) = (id(folder), id(file));
    folder != file && file.ancestors().any(|above| above == folder)
}

pub(crate) fn inherit_missing_folders(
    file: &Path,
    missing: &mut Vec<PathBuf>,
    earlier: Vec<PathBuf>,
) {
    for folder in earlier.into_iter().filter(|folder| is_above(folder, file)) {
        if !missing.iter().any(|known| id(known) == id(&folder)) {
            missing.push(folder);
        }
    }
    missing.sort_by_key(|folder| folder.components().count());
}

pub(crate) fn check_missing_folders(missing: &[PathBuf], file: &Path) -> Result<()> {
    match missing.iter().find(|folder| !is_above(folder, file)) {
        Some(other) => bail!("{} isn't above {}", other.display(), file.display()),
        None => Ok(()),
    }
}

/// The files of this PC.
pub struct LiveFiles;

impl Files for LiveFiles {
    fn read(&self, path: &Path) -> Result<Option<Vec<u8>>> {
        match std::fs::read(path) {
            Ok(bytes) => Ok(Some(bytes)),
            Err(e) if e.kind() == NotFound => Ok(None),
            Err(e) => Err(e).with_context(|| format!("read {}", path.display())),
        }
    }

    fn write(&self, path: &Path, bytes: &[u8]) -> Result<()> {
        make_folder_of(path)?;
        // In one piece, since half a file after a kill would look like the work of someone else.
        let whole = || -> Result<()> {
            let folder = path.parent().context("not a file")?;
            let mut file = tempfile::NamedTempFile::new_in(folder)?;
            file.write_all(bytes)?;
            file.persist(path)?;
            Ok(())
        };
        whole().with_context(|| format!("write {}", path.display()))
    }

    fn remove(&self, path: &Path) -> Result<()> {
        match std::fs::remove_file(path) {
            Err(e) if e.kind() != NotFound => {
                Err(e).with_context(|| format!("delete {}", path.display()))
            }
            _ => Ok(()),
        }
    }

    fn written_at(&self, path: &Path) -> Result<Option<u64>> {
        match std::fs::metadata(path) {
            Ok(found) => Ok(Some(found.last_write_time())),
            Err(e) if e.kind() == NotFound => Ok(None),
            Err(e) => Err(e).with_context(|| format!("read the time of {}", path.display())),
        }
    }

    fn make_newer(&self, path: &Path) -> Result<()> {
        let step = || {
            let file = std::fs::File::options().write(true).open(path)?;
            file.set_modified(file.metadata()?.modified()? + Duration::from_nanos(100))
        };
        step().with_context(|| format!("set the time of {}", path.display()))
    }

    fn is_file(&self, path: &Path) -> Result<bool> {
        Ok(path.is_file())
    }

    fn is_folder(&self, path: &Path) -> Result<bool> {
        Ok(path.is_dir())
    }

    fn list(&self, folder: &Path) -> Result<BTreeMap<PathBuf, Vec<u8>>> {
        let mut files = BTreeMap::new();
        walk(folder, Path::new(""), &mut files)?;
        Ok(files)
    }

    fn remove_folder_if_empty(&self, folder: &Path) -> Result<()> {
        match std::fs::remove_dir(folder) {
            Err(e) if !matches!(e.kind(), DirectoryNotEmpty | NotFound) => {
                Err(e).with_context(|| format!("delete {}", folder.display()))
            }
            _ => Ok(()),
        }
    }

    fn read_link(&self, path: &Path) -> Result<Option<Link>> {
        Ok(shortcut::load(path).ok())
    }

    fn write_link(&self, path: &Path, link: &Link) -> Result<()> {
        make_folder_of(path)?;
        shortcut::save(path, link).with_context(|| format!("write the shortcut {}", path.display()))
    }
}

fn make_folder_of(path: &Path) -> Result<()> {
    match path.parent() {
        Some(folder) => std::fs::create_dir_all(folder)
            .with_context(|| format!("make the folder {}", folder.display())),
        None => Ok(()),
    }
}

fn walk(root: &Path, below: &Path, files: &mut BTreeMap<PathBuf, Vec<u8>>) -> Result<()> {
    let folder = root.join(below);
    let entries = match std::fs::read_dir(&folder) {
        Ok(entries) => entries,
        Err(e) if e.kind() == NotFound => return Ok(()),
        Err(e) => return Err(e).with_context(|| format!("read {}", folder.display())),
    };
    for entry in entries {
        let entry = entry?;
        let path = below.join(entry.file_name());
        if entry.file_type()?.is_dir() {
            walk(root, &path, files)?;
        } else {
            let bytes = std::fs::read(entry.path())
                .with_context(|| format!("read {}", entry.path().display()))?;
            files.insert(path, bytes);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::FakePc;

    #[test]
    fn the_files_in_memory_behave_like_real_ones() {
        let temp = tempfile::tempdir().unwrap();
        let fake = FakePc::default();
        let root = temp.path().display().to_string();
        fake.add_folder(&root);
        for files in [&LiveFiles as &dyn Files, &fake] {
            let at = |path: &str| temp.path().join(path);
            let file = at("a\\b\\c.txt");
            assert_eq!(
                missing_folders(files, &file).unwrap(),
                [at("a"), at("a\\b")]
            );
            assert_eq!(files.read(&file).unwrap(), None);
            assert_eq!(files.written_at(&file).unwrap(), None);
            assert!(files.make_newer(&file).is_err());
            files.remove(&file).unwrap();
            files.write(&file, b"1").unwrap();
            files.write(&at("a\\d.txt"), b"2").unwrap();
            assert!(missing_folders(files, &file).unwrap().is_empty());
            assert_eq!(files.read(&at("A\\B\\C.txt")).unwrap().unwrap(), b"1");
            let written = files.written_at(&file).unwrap().unwrap();
            files.make_newer(&file).unwrap();
            assert_eq!(files.written_at(&file).unwrap(), Some(written + 1));
            assert_eq!(files.read(&file).unwrap().unwrap(), b"1");
            assert!(files.is_file(&file).unwrap() && !files.is_file(&at("a")).unwrap());
            assert!(files.is_folder(&at("a")).unwrap() && !files.is_folder(&file).unwrap());
            let listed: Vec<PathBuf> = files.list(&at("a")).unwrap().into_keys().collect();
            assert_eq!(listed, [Path::new("b\\c.txt"), Path::new("d.txt")]);
            assert!(files.list(&at("none")).unwrap().is_empty());
            assert_eq!(files.read_link(&file).unwrap(), None);
            files.remove_folder_if_empty(&at("a\\b")).unwrap();
            assert!(files.is_folder(&at("a\\b")).unwrap());
            files.remove(&file).unwrap();
            files.remove_folder_if_empty(&at("a\\b")).unwrap();
            files.remove_folder_if_empty(&at("a\\b")).unwrap();
            assert!(!files.is_folder(&at("a\\b")).unwrap());
            let link = Link {
                target: "C:\\Windows\\notepad.exe".into(),
                arguments: "x".into(),
                working_directory: "C:\\Windows".into(),
                icon: "C:\\Windows\\regedit.exe".into(),
                app_id: "NixWin.Test".into(),
            };
            let path = at("links\\x.lnk");
            files.write_link(&path, &link).unwrap();
            assert_eq!(files.read_link(&path).unwrap(), Some(link));
        }
    }
}
