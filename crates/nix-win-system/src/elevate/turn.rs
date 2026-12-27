//! Whose turn it is to change this PC, so that an administrator process that outlives the
//! win-rebuild that started it can tell.

use std::fs::{File, TryLockError};
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};

use super::store::new_run_name;

const LOCK: &str = "lock";
const NAME: &str = "turn";

/// The one win-rebuild of this user that may change the PC now. It holds a lock in the folder of
/// the state, which Windows gives back however the process ends, and it has a name of its own.
pub struct Turn {
    pub(super) folder: PathBuf,
    pub(super) name: String,
    _lock: File,
}

impl Turn {
    /// Wait for the turn, and say so.
    pub fn take(folder: &Path, say: &dyn Fn(&str)) -> Result<Self> {
        let path = folder.join(LOCK);
        let lock = || -> std::io::Result<File> {
            std::fs::create_dir_all(folder)?;
            let file = File::options()
                .create(true)
                .truncate(false)
                .write(true)
                .open(&path)?;
            match file.try_lock() {
                Ok(()) => {}
                Err(TryLockError::WouldBlock) => {
                    say("Waiting for another win-rebuild to finish");
                    file.lock()?;
                }
                Err(TryLockError::Error(e)) => return Err(e),
            }
            Ok(file)
        };
        let lock = lock().with_context(|| format!("failed to lock {}", path.display()))?;
        let name = new_run_name()?;
        let path = folder.join(NAME);
        std::fs::write(&path, &name)
            .with_context(|| format!("failed to write {}", path.display()))?;
        Ok(Self {
            folder: folder.to_path_buf(),
            name,
            _lock: lock,
        })
    }
}

/// Whether a win-rebuild has the turn. This writes nothing.
pub fn is_taken(folder: &Path) -> Result<bool> {
    let path = folder.join(LOCK);
    let lock = match File::open(&path) {
        Ok(lock) => lock,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(false),
        Err(e) => return Err(e).with_context(|| format!("open {}", path.display())),
    };
    match lock.try_lock_shared() {
        Ok(()) => Ok(false),
        Err(TryLockError::WouldBlock) => Ok(true),
        Err(TryLockError::Error(e)) => Err(e).with_context(|| format!("lock {}", path.display())),
    }
}

/// Fails when the turn of that name is over. The lock alone doesn't tell: the next win-rebuild
/// holds it too.
pub fn check(folder: &Path, name: &str) -> Result<()> {
    let of_now = || std::fs::read_to_string(folder.join(NAME)).context("read whose turn it is");
    if !is_taken(folder)? || of_now()? != name {
        bail!("the win-rebuild that asked for this has ended");
    }
    Ok(())
}
