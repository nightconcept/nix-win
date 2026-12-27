use std::collections::BTreeMap;
use std::io::ErrorKind::{DirectoryNotEmpty, NotFound};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};

use crate::shortcut::{self, Link};

pub trait Files: Send + Sync {
    /// The bytes of a file, or `None` when it isn't there.
    fn read(&self, path: &Path) -> Result<Option<Vec<u8>>>;
    /// Write a file, making the folders above it where they are missing.
    fn write(&self, path: &Path, bytes: &[u8]) -> Result<()>;
    /// Delete a file. One that isn't there is fine.
    fn remove(&self, path: &Path) -> Result<()>;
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

/// The folders above `path` that aren't there, the topmost first.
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

/// The folders to delete again can only be those above the file.
pub(crate) fn check_missing_folders(missing: &[PathBuf], file: &Path) -> Result<()> {
    let id = |path: &Path| path.display().to_string().to_lowercase();
    let above: Vec<String> = file.ancestors().skip(1).map(id).collect();
    match missing.iter().find(|folder| !above.contains(&id(folder))) {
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
        std::fs::write(path, bytes).with_context(|| format!("write {}", path.display()))
    }

    fn remove(&self, path: &Path) -> Result<()> {
        match std::fs::remove_file(path) {
            Err(e) if e.kind() != NotFound => {
                Err(e).with_context(|| format!("delete {}", path.display()))
            }
            _ => Ok(()),
        }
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
            files.remove(&file).unwrap();
            files.write(&file, b"1").unwrap();
            files.write(&at("a\\d.txt"), b"2").unwrap();
            assert!(missing_folders(files, &file).unwrap().is_empty());
            assert_eq!(files.read(&at("A\\B\\C.txt")).unwrap().unwrap(), b"1");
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
