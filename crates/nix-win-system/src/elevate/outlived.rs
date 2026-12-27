//! For tests: an administrator process that goes on after the win-rebuild that started it ended.

use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Sender, channel};
use std::thread::JoinHandle;

use anyhow::{Context, Result, bail};

use super::store::Store;
use super::{Job, Launcher, Operation, Turn, run_with, serve_with};
use crate::testing::FakePc;
use crate::win::own_sid;

/// A thread that does what the process would, and stands still before one of its writes.
pub struct Outlived {
    process: Option<JoinHandle<()>>,
    go_on: Sender<()>,
}

struct Starter<'a> {
    fake: &'a FakePc,
    root: PathBuf,
    writes: usize,
    started: RefCell<Option<Outlived>>,
}

impl Launcher for Starter<'_> {
    fn launch(&self, args: &[String]) -> Result<Option<u32>> {
        let job = Job::parse(args)?;
        let store = store(&self.root)?;
        let (reached, stands_still) = channel();
        let (go_on, wait) = channel();
        let fake = self.fake.of_another_process(self.writes, reached, wait);
        let process = std::thread::spawn(move || {
            serve_with(&job, &store, &job.user, |_| Ok(fake.pc())).unwrap();
        });
        // An error means that it finished before that write.
        let _ = stands_still.recv();
        *self.started.borrow_mut() = Some(Outlived {
            process: Some(process),
            go_on,
        });
        bail!("this win-rebuild was ended")
    }
}

fn store(root: &Path) -> Result<Store> {
    Ok(Store::of_user(root.to_path_buf(), &own_sid()?))
}

impl Outlived {
    /// Start the operations, let `writes` writes through, and go away. `root` stands for the folder
    /// below Program Files. None when there was nothing to start.
    pub fn start(
        fake: &FakePc,
        operations: Vec<Operation>,
        turn: &Turn,
        root: &Path,
        writes: usize,
    ) -> Result<Option<Self>> {
        let starter = Starter {
            fake,
            root: root.to_path_buf(),
            writes,
            started: RefCell::default(),
        };
        let ended = run_with(&fake.pc(), operations, turn, &starter, &store(root)?);
        let started = starter.started.into_inner();
        if started.is_none() {
            ended.context("the administrator's step didn't start")?;
        }
        Ok(started)
    }

    /// Let it do the write that it stands before, and what it does after that.
    pub fn go_on(&self) {
        let _ = self.go_on.send(());
    }

    pub fn finish(mut self) {
        self.go_on();
        if let Some(process) = self.process.take() {
            process.join().unwrap();
        }
    }
}

impl Drop for Outlived {
    fn drop(&mut self) {
        self.go_on();
    }
}

/// [`super::wait_for_earlier`] with `root` for the folder below Program Files.
pub fn wait_in(root: &Path, user_sid: &str, say: &dyn Fn(&str)) -> Result<()> {
    store(root)?.writer_is_at_work(user_sid, Some(say))?;
    Ok(())
}
