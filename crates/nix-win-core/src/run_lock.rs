use std::cell::RefCell;
use std::fs::{File, TryLockError};
use std::path::{Path, PathBuf};
use std::rc::{Rc, Weak};

use anyhow::{Context, Result};

/// Keeps other runs away while win-rebuild reads or changes what two must not touch at once.
///
/// A run makes one, and everything in it that needs the lock calls [`hold`](Self::hold). So a command can
/// hold it and call another that does too.
pub struct RunLock {
    path: PathBuf,
    held: RefCell<Weak<File>>,
}

/// The lock is given back when the last of these is dropped. Windows does it when the process ends, however
/// that happens.
pub struct Held(#[allow(dead_code)] Rc<File>);

impl RunLock {
    pub fn new(cache: &Path) -> Self {
        Self {
            path: cache.join("lock"),
            held: RefCell::default(),
        }
    }

    /// Waits for another run of this user, and says so. Doesn't wait when this run holds it already.
    pub fn hold(&self, say: &dyn Fn(&str)) -> Result<Held> {
        if let Some(file) = self.held.borrow().upgrade() {
            return Ok(Held(file));
        }
        let lock = || -> std::io::Result<File> {
            if let Some(folder) = self.path.parent() {
                std::fs::create_dir_all(folder)?;
            }
            let file = File::options()
                .create(true)
                .truncate(false)
                .write(true)
                .open(&self.path)?;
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
        let file = lock().with_context(|| format!("failed to lock {}", self.path.display()))?;
        let file = Rc::new(file);
        self.held.replace(Rc::downgrade(&file));
        Ok(Held(file))
    }
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc;
    use std::time::Duration;

    use super::*;

    #[test]
    fn a_second_run_waits_until_the_first_has_let_go_everywhere() {
        let cache = tempfile::tempdir().unwrap();
        let first = RunLock::new(cache.path());
        // Waiting for itself would never end.
        let hold = || first.hold(&|_| panic!("nothing to wait for")).unwrap();
        let outer = hold();
        let inner = hold();
        let (send, events) = mpsc::channel();
        std::thread::scope(|scope| {
            scope.spawn(|| {
                let send = send;
                let said = send.clone();
                let second = RunLock::new(cache.path());
                let _held = second.hold(&move |_| said.send("waits").unwrap()).unwrap();
                send.send("has it").unwrap();
            });
            assert_eq!(events.recv().unwrap(), "waits");
            drop(outer);
            let early = events.recv_timeout(Duration::from_millis(100));
            assert!(early.is_err(), "{early:?}");
            drop(inner);
            assert_eq!(events.recv().unwrap(), "has it");
        });
        drop(hold());
    }
}
