//! What a run with `NIX_WIN_CACHE` may change: only what really is in that folder.

use std::io::{Error, ErrorKind, Result};
use std::path::{Path, PathBuf};

/// Where a path leads once every link in it is followed. What isn't there yet is kept as it is written.
pub(super) fn resolved(path: &Path) -> Result<PathBuf> {
    let path = std::path::absolute(path)?;
    let mut at = path.as_path();
    let mut missing = Vec::new();
    loop {
        match at.canonicalize() {
            Ok(found) => {
                return Ok(missing
                    .iter()
                    .rev()
                    .fold(found, |path, name| path.join(name)));
            }
            // A link that leads nowhere for now is there all the same.
            Err(e) if e.kind() == ErrorKind::NotFound && at.symlink_metadata().is_err() => {}
            Err(e) => return Err(e),
        }
        let (Some(name), Some(parent)) = (at.file_name(), at.parent()) else {
            return Err(Error::from(ErrorKind::NotFound));
        };
        missing.push(name);
        at = parent;
    }
}

/// False also when that can't be told.
pub(super) fn is_in(path: &Path, folder: &Path) -> bool {
    match (resolved(path), resolved(folder)) {
        (Ok(path), Ok(folder)) => path.starts_with(folder),
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn junction(from: &Path, to: &Path) {
        let mut mklink = std::process::Command::new("cmd");
        mklink.args(["/d", "/c", "mklink", "/J"]).args([from, to]);
        assert!(mklink.output().unwrap().status.success());
    }

    #[test]
    fn a_path_is_where_its_links_lead_and_not_where_its_text_says() {
        let temp = tempfile::tempdir().unwrap();
        let (cache, outside) = (temp.path().join("cache"), temp.path().join("outside"));
        for folder in [&cache, &outside] {
            std::fs::create_dir(folder).unwrap();
        }
        junction(&cache.join("link"), &outside);
        junction(&outside.join("back"), &cache);
        for (path, is_inside) in [
            (cache.clone(), true),
            (cache.join("not/there/yet"), true),
            (cache.join("../outside"), false),
            (temp.path().join("cache of another"), false),
            (cache.join("link"), false),
            (cache.join("link/not/there"), false),
            (outside.join("back/a"), true),
            (temp.path().join("CACHE/a"), true),
        ] {
            assert_eq!(is_in(&path, &cache), is_inside, "{}", path.display());
        }
        std::fs::remove_dir(outside.join("back")).unwrap();
        std::fs::remove_dir(&outside).unwrap();
        assert!(!is_in(&cache.join("link/a"), &cache));
    }
}
