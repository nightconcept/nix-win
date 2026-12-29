//! The apps of this PC, as the engine of a switch works with them.

use std::path::PathBuf;
use std::rc::Rc;

use anyhow::{Context, Result};
use nix_win_packages::{Runner, SystemRunner};
use serde_json::Value;

use super::{AppRecord, Changes, Goal, Packages, Wanted};
use crate::run_lock::{Held, RunLock};
use crate::switch::{AppChanges, AppsGoal};

/// Looks up an environment variable.
type Var = Box<dyn Fn(&str) -> Option<String>>;

/// Every package manager of this PC, for one run at a time.
pub(crate) struct Managers {
    pub cache: PathBuf,
    pub only_in: Option<PathBuf>,
    pub runner: Box<dyn Runner>,
    pub var: Var,
    pub lock: RunLock,
}

impl Managers {
    pub fn of_this_pc(cache: PathBuf, only_in: Option<PathBuf>) -> Self {
        Self {
            lock: RunLock::new(&cache),
            cache,
            only_in,
            runner: Box::new(SystemRunner),
            var: Box::new(|name| std::env::var(name).ok()),
        }
    }

    pub fn with<T>(&self, held: &Held, work: impl FnOnce(&Packages) -> T) -> T {
        let packages = Packages::new(&self.cache, &*self.runner, &*self.var, held);
        work(&packages.only_in(self.only_in.clone()))
    }

    /// `None` when neither the plan nor a rollback has to do with apps.
    pub fn compare(
        self: &Rc<Self>,
        wanted: &Wanted,
        goal: AppsGoal,
        say: &dyn Fn(&str),
    ) -> Result<Option<Box<dyn AppChanges>>> {
        let since: Vec<AppRecord> = match &goal {
            AppsGoal::Switch => Vec::new(),
            AppsGoal::Rollback(since) => since
                .iter()
                .map(|record| serde_json::from_value(record.clone()))
                .collect::<Result<_, _>>()
                .context("the record of the apps can't be read")?,
        };
        let is_empty = |record: &AppRecord| *record == AppRecord::default();
        if *wanted == Wanted::default() && since.iter().all(is_empty) {
            return Ok(None);
        }
        let goal = match goal {
            AppsGoal::Switch => Goal::Switch,
            AppsGoal::Rollback(_) => Goal::Rollback { since: &since },
        };
        let held = self.lock.hold(say)?;
        say("Looking at the installed apps");
        Ok(Some(Box::new(Compared {
            changes: self.with(&held, |packages| packages.compare(wanted, goal)),
            managers: self.clone(),
            held,
        })))
    }
}

/// It keeps the lock, so that no other run comes between the look and the changes.
struct Compared {
    changes: Changes,
    managers: Rc<Managers>,
    held: Held,
}

impl AppChanges for Compared {
    fn lines(&self) -> Vec<String> {
        self.changes.lines()
    }

    fn has_changes(&self) -> bool {
        self.changes.has_changes()
    }

    fn problems(&self) -> Vec<String> {
        self.changes.problems().map(ToString::to_string).collect()
    }

    fn expected(&self) -> Value {
        serde_json::to_value(self.changes.expected()).expect("a record encodes")
    }

    fn apply(&self, say: &dyn Fn(&str)) -> (Value, Vec<String>) {
        let managers = &self.managers;
        let (record, problems) =
            managers.with(&self.held, |packages| packages.apply(&self.changes, say));
        let record = serde_json::to_value(record).expect("a record encodes");
        (record, problems.iter().map(ToString::to_string).collect())
    }
}
