use std::collections::BTreeMap;
use std::io::ErrorKind::{DirectoryNotEmpty, NotFound};
use std::os::windows::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context, Result, bail};
use tempfile::TempPath;
use windows::Win32::Foundation::ERROR_UNABLE_TO_MOVE_REPLACEMENT;
use windows::Win32::Storage::FileSystem::{REPLACE_FILE_FLAGS, ReplaceFileW};
use windows::core::{HSTRING, PCWSTR};

use crate::shortcut::{self, Link, saved_form};

pub trait Files: Send + Sync {
    /// The bytes of a file, or `None` when it isn't there.
    fn read(&self, path: &Path) -> Result<Option<Vec<u8>>>;
    /// Write a file, making the folders above it where they are missing. One that is there keeps its
    /// access rights.
    fn write(&self, path: &Path, bytes: &[u8]) -> Result<()>;
    /// Delete a file. One that isn't there is fine.
    fn remove(&self, path: &Path) -> Result<()>;
    /// When a file was last written, as a FILETIME, or `None` when it isn't there.
    fn written_at(&self, path: &Path) -> Result<Option<u64>>;
    /// Move that time on by the smallest step, which is 100 nanoseconds.
    fn make_newer(&self, path: &Path) -> Result<()>;
    fn is_file(&self, path: &Path) -> Result<bool>;
    /// Whether it is a symbolic link, also one that leads nowhere. `write` and `write_link` refuse one.
    fn is_symbolic_link(&self, path: &Path) -> Result<bool>;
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
        check_no_link(self, path)?;
        check_not_read_only(path)?;
        make_folder_of(path)?;
        let write = |new: &Path| Ok(std::fs::write(new, bytes)?);
        write_whole(path, write).with_context(|| format!("write {}", path.display()))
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

    fn is_symbolic_link(&self, path: &Path) -> Result<bool> {
        match std::fs::symlink_metadata(path) {
            Ok(found) => Ok(found.is_symlink()),
            Err(e) if e.kind() == NotFound => Ok(false),
            Err(e) => Err(e).with_context(|| format!("look at {}", path.display())),
        }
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
        check_no_link(self, path)?;
        check_not_read_only(path)?;
        make_folder_of(path)?;
        write_whole(path, |new| shortcut::save(new, link))
            .with_context(|| format!("write the shortcut {}", path.display()))
    }
}

/// Fails for a symbolic link: someone keeps the file elsewhere, and neither the link nor that file
/// is nix-win's to replace.
pub(crate) fn check_no_link(files: &dyn Files, path: &Path) -> Result<()> {
    if files.is_symbolic_link(path)? {
        bail!(
            "{} is a symbolic link, which nix-win leaves alone; delete the link, or take the file \
             out of the config",
            path.display()
        );
    }
    Ok(())
}

// Windows says only that access is denied.
fn check_not_read_only(path: &Path) -> Result<()> {
    if std::fs::metadata(path).is_ok_and(|file| file.permissions().readonly()) {
        bail!(
            "{} is read-only; clear that box in its properties first",
            path.display()
        );
    }
    Ok(())
}

// In one piece, since half a file after a kill would look like the work of someone else.
fn write_whole(path: &Path, write: impl FnOnce(&Path) -> Result<()>) -> Result<()> {
    let folder = path.parent().context("not a file")?;
    let new = tempfile::NamedTempFile::new_in(folder)?.into_temp_path();
    write(&new)?;
    match path.is_file() {
        true => replace(path, new),
        false => Ok(new.persist(path)?),
    }
}

// Unlike a rename, this keeps the access rights, attributes and streams of the old file.
fn replace(old: &Path, new: TempPath) -> Result<()> {
    // SAFETY: both paths outlive the call.
    let replaced = unsafe {
        ReplaceFileW(
            &HSTRING::from(old),
            &HSTRING::from(&*new),
            PCWSTR::null(),
            REPLACE_FILE_FLAGS(0),
            None,
            None,
        )
    };
    match replaced {
        // The old file is gone by then, and the new one still has its own name.
        Err(e) if e.code() == ERROR_UNABLE_TO_MOVE_REPLACEMENT.to_hresult() => {
            Ok(new.persist(old)?)
        }
        done => Ok(done?),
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
    use crate::tools::Tools;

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

    // What icacls says of a file, without its path.
    fn access(path: &Path, change: &[&str]) -> String {
        let shown =
            Tools::default().run("icacls.exe", &[&[path.to_str().unwrap()], change].concat());
        let shown = String::from_utf8_lossy(&shown.unwrap().stdout).into_owned();
        shown.replace(path.to_str().unwrap(), "")
    }

    #[test]
    fn a_file_that_is_written_again_keeps_its_access_rights_and_streams() {
        let temp = tempfile::tempdir().unwrap();
        let file = temp.path().join("f");
        let note = temp.path().join("f:note");
        std::fs::write(&file, "theirs").unwrap();
        std::fs::write(&note, "a stream").unwrap();
        let me = crate::win::own_sid().unwrap();
        let plain = access(&file, &[]);
        let full = format!("*{me}:F");
        access(&file, &["/inheritance:r", "/grant", &full, "*S-1-1-0:R"]);
        let own = access(&file, &[]);
        assert_ne!(own, plain);
        let link = Link {
            target: "C:\\x.exe".into(),
            ..Link::default()
        };
        for bytes in [Some(&b"ours"[..]), None, Some(b"theirs")] {
            match bytes {
                Some(bytes) => {
                    LiveFiles.write(&file, bytes).unwrap();
                    assert_eq!(std::fs::read(&file).unwrap(), bytes);
                }
                None => {
                    LiveFiles.write_link(&file, &link).unwrap();
                    let said = LiveFiles.read_link(&file).unwrap().unwrap();
                    assert_eq!(said.target, link.target);
                }
            }
            assert_eq!(access(&file, &[]), own);
            assert_eq!(std::fs::read(&note).unwrap(), b"a stream");
        }
        assert_eq!(std::fs::read_dir(temp.path()).unwrap().count(), 1);
    }

    #[test]
    fn a_symbolic_link_and_what_it_leads_to_are_left_alone() {
        // Windows makes this one, on every PC with this drive.
        let of_windows = Path::new("C:\\Users\\All Users");
        assert!(!of_windows.exists() || LiveFiles.is_symbolic_link(of_windows).unwrap());
        let temp = tempfile::tempdir().unwrap();
        let (file, link) = (temp.path().join("f"), temp.path().join("l.lnk"));
        std::fs::write(&file, "theirs").unwrap();
        if let Err(e) = std::os::windows::fs::symlink_file(&file, &link) {
            // Windows without its developer mode lets only an administrator make one.
            assert_eq!(e.raw_os_error(), Some(1314));
            return;
        }
        let says = Link {
            target: "C:\\x.exe".into(),
            ..Link::default()
        };
        for target in ["theirs", "gone"] {
            for done in [
                LiveFiles.write(&link, b"ours"),
                LiveFiles.write_link(&link, &says),
            ] {
                assert!(done.unwrap_err().to_string().contains("symbolic link"));
            }
            assert!(std::fs::symlink_metadata(&link).unwrap().is_symlink());
            if target == "theirs" {
                assert_eq!(std::fs::read(&file).unwrap(), b"theirs");
                std::fs::remove_file(&file).unwrap();
            }
        }
    }
}
