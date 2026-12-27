use std::fs::{File, TryLockError};
use std::path::Path;

use anyhow::{Context, Result};

/// Held while win-rebuild reads or changes what another run must not touch meanwhile. Windows gives it
/// back when the process ends, however that happens.
pub struct RunLock(#[allow(dead_code)] File);

impl RunLock {
    /// Waits for another run of this user, and says so.
    pub fn take(cache: &Path, say: &dyn Fn(&str)) -> Result<Self> {
        let path = cache.join("lock");
        let lock = || -> std::io::Result<File> {
            std::fs::create_dir_all(cache)?;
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
        Ok(Self(lock().with_context(|| {
            format!("failed to lock {}", path.display())
        })?))
    }
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc;
    use std::time::Duration;

    use super::*;

    #[test]
    fn a_second_run_waits_for_the_first() {
        let cache = tempfile::tempdir().unwrap();
        let first = RunLock::take(cache.path(), &|_| panic!("nothing to wait for")).unwrap();
        let (send, events) = mpsc::channel();
        std::thread::scope(|scope| {
            scope.spawn(|| {
                let send = send;
                let said = send.clone();
                let _second =
                    RunLock::take(cache.path(), &move |_| said.send("waits").unwrap()).unwrap();
                send.send("has it").unwrap();
            });
            assert_eq!(events.recv().unwrap(), "waits");
            let early = events.recv_timeout(Duration::from_millis(100));
            assert!(early.is_err(), "{early:?}");
            drop(first);
            assert_eq!(events.recv().unwrap(), "has it");
        });
    }
}
