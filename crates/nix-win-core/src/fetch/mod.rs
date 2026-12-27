//! Fetches the locked inputs into the cache. Each tree is checked against its `narHash` before
//! it gets its final name, so a tree in the cache is a whole and a checked one.

mod archive;
mod git;
mod tree;

use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use base64::{Engine, engine::general_purpose::STANDARD};

use crate::lock::{Lock, Source};
use crate::nar::{Node, nar_hash};
use crate::redact::redact;

pub use archive::{Download, download};

#[derive(Debug, PartialEq, Eq)]
pub struct Fetched {
    pub dir: PathBuf,
    /// Files that Windows can't hold.
    pub left_out: Vec<String>,
}

pub struct Fetcher {
    trees: PathBuf,
}

impl Fetcher {
    pub fn new(cache: &Path) -> Self {
        Self {
            trees: cache.join("trees"),
        }
    }

    /// The folder with an input's tree, if it is already here or needs no fetching.
    pub fn cached(&self, lock: &Lock, name: &str) -> Result<Option<PathBuf>> {
        match lock.source(name)? {
            Source::Folder(path) => {
                check_folder(name, &path, lock.nar_hash(name)?)?;
                Ok(Some(path))
            }
            Source::Relative { .. } => Ok(None),
            Source::Archive { .. } | Source::Git { .. } => {
                let dir = self.tree_dir(lock.nar_hash(name)?)?;
                Ok(dir.is_dir().then_some(dir))
            }
        }
    }

    /// Fetch an input that `cached` didn't have.
    pub fn fetch(&self, lock: &Lock, name: &str) -> Result<Fetched> {
        if let Some(dir) = self.cached(lock, name)? {
            return Ok(Fetched {
                dir,
                left_out: Vec::new(),
            });
        }
        let wanted = lock.nar_hash(name)?;
        let source = lock.source(name)?;
        std::fs::create_dir_all(&self.trees)
            .with_context(|| format!("failed to make {}", self.trees.display()))?;
        remove_abandoned(&self.trees);
        let node = load(&source, &self.trees)
            .with_context(|| format!("failed to fetch the input '{name}'"))?;
        self.store(name, &node, wanted)
    }

    fn store(&self, name: &str, node: &Node, wanted: &str) -> Result<Fetched> {
        let found = nar_hash(node);
        if found != wanted {
            bail!(
                "the input '{name}' isn't what flake.lock says\n  locked:  {wanted}\n  fetched: {found}"
            );
        }
        let dir = self.tree_dir(wanted)?;
        let entry = dir.parent().context("the cache has no folder")?;
        std::fs::create_dir_all(&self.trees)
            .with_context(|| format!("failed to make {}", self.trees.display()))?;
        let staging = tempfile::Builder::new()
            .prefix(".partial-")
            .tempdir_in(&self.trees)
            .context("failed to make a folder in the cache")?;
        let left_out = tree::write(node, &staging.path().join("source"))
            .with_context(|| format!("failed to write the input '{name}' to the cache"))?;
        move_into_place(staging.path(), entry)?;
        Ok(Fetched { dir, left_out })
    }

    fn tree_dir(&self, nar_hash: &str) -> Result<PathBuf> {
        let digest = nar_hash
            .strip_prefix("sha256-")
            .and_then(|text| STANDARD.decode(text).ok())
            .filter(|bytes| bytes.len() == 32)
            .with_context(|| format!("'{nar_hash}' isn't a sha256 narHash"))?;
        let hex: String = digest.iter().map(|b| format!("{b:02x}")).collect();
        Ok(self.trees.join(hex).join("source"))
    }
}

/// Compare a folder that is used where it is with the hash in the lock.
pub(crate) fn check_folder(name: &str, path: &Path, wanted: &str) -> Result<()> {
    if nar_hash(&tree::read(path)?) != wanted {
        bail!(
            "the input '{name}' ({}) has changed since it was locked, so flake.lock is stale",
            path.display()
        );
    }
    Ok(())
}

fn load(source: &Source, temp: &Path) -> Result<Node> {
    match source {
        Source::Archive { url, git_url, rev } => match (download(url)?, git_url, rev) {
            (Download::Got(bytes), _, _) => {
                archive::unpack(&bytes).with_context(|| format!("failed to read {}", redact(url)))
            }
            (Download::Refused(_), Some(git_url), Some(rev)) => {
                git::checkout(git_url, rev, None, temp)
            }
            (Download::Refused(status), _, _) => {
                bail!("{} answered {status}", redact(url))
            }
        },
        Source::Git {
            url,
            rev,
            reference,
        } => git::checkout(url, rev, reference.as_deref(), temp),
        Source::Folder(_) | Source::Relative { .. } => bail!("a folder isn't fetched"),
    }
}

/// A run that was killed leaves its unfinished folder, which for nixpkgs is hundreds of megabytes.
/// Only day-old ones go, since another run may be filling a newer one.
fn remove_abandoned(trees: &Path) {
    let day = std::time::Duration::from_secs(24 * 60 * 60);
    for entry in std::fs::read_dir(trees).into_iter().flatten().flatten() {
        let unfinished = entry.file_name().to_string_lossy().starts_with('.');
        let age = entry.metadata().and_then(|meta| meta.modified());
        if unfinished && age.is_ok_and(|time| time.elapsed().is_ok_and(|age| age > day)) {
            let _ = std::fs::remove_dir_all(entry.path());
        }
    }
}

/// Rename `from` to `to`. Another run may have made `to` meanwhile, which is as good.
/// A virus scanner can hold new files for a moment, so a refused rename is tried again.
pub(crate) fn move_into_place(from: &Path, to: &Path) -> Result<()> {
    let mut wait = std::time::Duration::from_millis(100);
    loop {
        match std::fs::rename(from, to) {
            Ok(()) => return Ok(()),
            Err(_) if to.exists() => return Ok(()),
            Err(_) if wait.as_secs() < 10 => {
                std::thread::sleep(wait);
                wait *= 2;
            }
            Err(e) => {
                return Err(e).with_context(|| format!("failed to rename to {}", to.display()));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::nar::Dir;

    fn sample() -> Node {
        let file = Node::File {
            executable: true,
            contents: b"hi\n".to_vec(),
        };
        Node::Dir(Dir::from([(b"a.txt".to_vec(), file)]))
    }

    fn lock_for(url: &str, nar_hash: &str) -> Lock {
        Lock::parse(
            &json!({
                "version": 7, "root": "root",
                "nodes": {
                    "root": { "inputs": { "a": "a" } },
                    "a": { "locked": { "type": "tarball", "url": url, "narHash": nar_hash } },
                }
            })
            .to_string(),
        )
        .unwrap()
    }

    #[test]
    fn a_checked_tree_is_found_again() {
        let cache = tempfile::tempdir().unwrap();
        let fetcher = Fetcher::new(cache.path());
        let hash = nar_hash(&sample());
        let lock = lock_for("https://h/a.tar.gz", &hash);
        assert_eq!(fetcher.cached(&lock, "a").unwrap(), None);
        let dir = fetcher.store("a", &sample(), &hash).unwrap().dir;
        assert_eq!(std::fs::read(dir.join("a.txt")).unwrap(), b"hi\n");
        assert_eq!(fetcher.cached(&lock, "a").unwrap(), Some(dir.clone()));
        assert_eq!(fetcher.store("a", &sample(), &hash).unwrap().dir, dir);
    }

    #[test]
    fn a_wrong_hash_leaves_nothing_in_the_cache() {
        let cache = tempfile::tempdir().unwrap();
        let fetcher = Fetcher::new(cache.path());
        let wanted = nar_hash(&Node::Dir(Dir::new()));
        let err = fetcher.store("a", &sample(), &wanted).unwrap_err();
        assert!(err.to_string().contains("isn't what flake.lock says"));
        assert!(!cache.path().join("trees").exists());
    }

    #[test]
    fn a_changed_folder_input_is_stale() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("f"), "1").unwrap();
        let hash = nar_hash(&tree::read(dir.path()).unwrap());
        let text = json!({
            "version": 7, "root": "root",
            "nodes": {
                "root": { "inputs": { "a": "a" } },
                "a": { "locked": { "type": "path", "path": dir.path(), "narHash": hash } },
            }
        });
        let lock = Lock::parse(&text.to_string()).unwrap();
        let fetcher = Fetcher::new(dir.path());
        assert!(fetcher.cached(&lock, "a").unwrap().is_some());
        std::fs::write(dir.path().join("f"), "2").unwrap();
        let err = fetcher.cached(&lock, "a").unwrap_err().to_string();
        assert!(err.contains("stale"), "{err}");
    }
}
