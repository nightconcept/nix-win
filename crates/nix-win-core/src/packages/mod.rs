//! Scoop, winget and npm apps, for commands that hold a plan.
//!
//! Each manager is compared and applied as a whole, unlike the kinds with an [`Applier`]: what happens to
//! one app depends on all that are declared.
//!
//! 1. [`Wanted::of_plan`] takes what a plan declares.
//! 2. [`Packages::compare`] reads the PC and gives the [`Changes`], for a switch or a rollback. A dry run
//!    ends here.
//! 3. [`Packages::apply`] carries them out. Call it without changes too: it also cleans up what a killed
//!    run left. Its report has every app that isn't as declared, and `Report::into_result` makes that one
//!    error.
//!
//! [`Applier`]: crate::kinds::Applier

mod versions;
mod wanted;

use std::path::{Path, PathBuf};

use anyhow::{Result, anyhow};
use nix_win_packages::npm::Npm;
use nix_win_packages::scoop::{Scoop, Setup};
use nix_win_packages::winget::Winget;
use nix_win_packages::{
    Action, Activation, Change, Manager, Plan, Problem, Report, Runner, npm, redact, scoop, winget,
};

use crate::run_lock::RunLock;

pub use versions::Updated;
pub use wanted::Wanted;

/// The kinds of plan entry that belong here.
pub const KINDS: [&str; 4] = ["npm", "package", "scoop", "winget"];

const WINGET: &str = "winget.exe";

/// Scoop apps that bring npm.
const NODE: [&str; 2] = ["nodejs", "nodejs-lts"];

/// Why the apps are compared.
#[derive(Debug, Clone, Copy)]
pub enum Goal<'a> {
    Switch,
    /// Go back from the generation that wanted `from`. Apps that only `from` declares are uninstalled
    /// whatever cleanup is, and no app's data is deleted.
    Rollback {
        from: &'a Wanted,
    },
}

/// The package managers of this PC.
pub struct Packages<'a> {
    runner: &'a dyn Runner,
    /// Looks up an environment variable.
    var: &'a dyn Fn(&str) -> Option<String>,
    scratch: PathBuf,
}

/// What `apply` would do, and what isn't as declared.
#[derive(Debug, Default)]
pub struct Changes {
    scoop: Option<scoop::Plan>,
    private_hosts: Vec<scoop::PrivateHost>,
    winget: Option<winget::Plan>,
    npm: Option<npm::Plan>,
    /// Scoop has to install npm first.
    npm_later: Option<npm::Desired>,
    /// Managers that can't be read, so nothing of theirs is changed.
    unread: Vec<Problem>,
}

impl Changes {
    fn plans(&self) -> impl Iterator<Item = &Plan> {
        let scoop = self.scoop.as_deref();
        let winget = self.winget.as_deref();
        [scoop, winget, self.npm.as_deref()].into_iter().flatten()
    }

    pub fn has_changes(&self) -> bool {
        self.plans().any(Plan::has_changes)
    }

    /// One line for each change, and for each app that is left alone for a reason worth knowing.
    pub fn lines(&self) -> Vec<String> {
        let mut lines = Vec::new();
        for plan in self.plans() {
            for change in &plan.changes {
                let purge = Change {
                    action: Action::Purge,
                    ..change.clone()
                };
                match change.action {
                    Action::Purge => {}
                    Action::Uninstall if plan.changes.contains(&purge) => {
                        lines.push(format!("{change}, and delete its saved data"));
                    }
                    _ => lines.push(change.to_string()),
                }
            }
        }
        if self.npm_later.is_some() {
            lines.push("npm: leave npm: it isn't here until Scoop has installed Node".into());
        }
        lines
    }

    /// What can't be put as declared this time.
    pub fn problems(&self) -> impl Iterator<Item = &Problem> {
        let planned = self.plans().flat_map(|plan| &plan.problems);
        self.unread.iter().chain(planned)
    }
}

impl<'a> Packages<'a> {
    /// The lock is asked for because Scoop's commands and nix-win's own folders are for one run at a time.
    pub fn new(
        cache: &Path,
        runner: &'a dyn Runner,
        var: &'a dyn Fn(&str) -> Option<String>,
        _held: &'a RunLock,
    ) -> Self {
        Self {
            runner,
            var,
            scratch: cache.join("packages"),
        }
    }

    /// Read the PC and compare. Changes nothing but nix-win's own folder. A manager that can't be read is
    /// a problem and doesn't stop the others.
    pub fn compare(&self, wanted: &Wanted, goal: Goal) -> Changes {
        let (wanted, activation) = match goal {
            Goal::Switch => (wanted.clone(), Activation::Switch),
            Goal::Rollback { from } => (wanted.after(from), Activation::Rollback),
        };
        let mut changes = Changes {
            private_hosts: wanted.private_hosts.clone(),
            ..Changes::default()
        };
        if let Some(desired) = &wanted.scoop {
            let plan = self.scoop(&wanted.private_hosts).and_then(|scoop| {
                let observed = scoop.read(desired)?;
                scoop::compare(desired, &observed, activation)
            });
            changes.scoop = kept(Manager::Scoop, plan, &mut changes.unread);
        }
        if let Some(desired) = &wanted.winget {
            let winget = self.winget();
            let plan = winget
                .read(desired)
                .and_then(|observed| winget::compare(desired, &observed))
                .map(|plan| winget.without_unavailable(plan));
            changes.winget = kept(Manager::Winget, plan, &mut changes.unread);
        }
        if let Some(desired) = &wanted.npm {
            let has_node = |desired: &scoop::Desired| {
                let mut apps = desired.apps.iter();
                apps.any(|app| NODE.contains(&app.name.to_ascii_lowercase().as_str()))
            };
            let plan = if self.find_npm().is_none() && wanted.scoop.as_ref().is_some_and(has_node) {
                changes.npm_later = Some(desired.clone());
                npm::compare(desired, &npm::Observed::default())
            } else {
                self.compare_npm(desired)
            };
            changes.npm = kept(Manager::Npm, plan, &mut changes.unread);
        }
        changes
    }

    /// Carry out the changes, and `say` each step before it starts. What fails is in the report, and
    /// doesn't stop the rest.
    pub fn apply(&self, changes: &Changes, say: &dyn Fn(&str)) -> Report {
        let mut report = Report {
            problems: changes.unread.clone(),
            ..Report::default()
        };
        if let Some(plan) = &changes.scoop {
            match self.scoop(&changes.private_hosts) {
                Ok(scoop) => report.merge(scoop.apply(plan, say)),
                Err(e) => report.problems.push(unusable(Manager::Scoop, &e)),
            }
        }
        if let Some(plan) = &changes.winget {
            report.merge(self.winget().apply(plan, say));
        }
        let npm = match &changes.npm_later {
            Some(desired) => self.compare_npm(desired).map(Some),
            None => Ok(None),
        };
        let applied = npm.and_then(|later| {
            let plan = later.as_ref().or(changes.npm.as_ref());
            plan.map(|plan| Ok(self.npm()?.apply(plan, say)))
                .transpose()
        });
        match applied {
            Ok(applied) => report.merge(applied.unwrap_or_default()),
            Err(e) => report.problems.push(unusable(Manager::Npm, &e)),
        }
        report
    }

    fn compare_npm(&self, desired: &npm::Desired) -> Result<npm::Plan> {
        let npm = self.npm()?;
        let plan = npm::compare(desired, &npm.read()?)?;
        Ok(npm.without_unavailable(plan))
    }

    fn setup(&self) -> Result<Setup> {
        Setup::locate(self.var, self.scratch.clone())
    }

    fn scoop(&self, private_hosts: &[scoop::PrivateHost]) -> Result<Scoop<'_>> {
        let setup = Setup {
            private_hosts: private_hosts.to_vec(),
            ..self.setup()?
        };
        Ok(Scoop {
            runner: self.runner,
            setup,
        })
    }

    fn winget(&self) -> Winget<'_> {
        Winget {
            runner: self.runner,
            program: WINGET.into(),
            scratch: self.scratch.clone(),
        }
    }

    fn npm(&self) -> Result<Npm<'_>> {
        let program = self.find_npm().ok_or_else(|| {
            anyhow!("npm isn't on this PC; Node brings it, such as the Scoop app main/nodejs-lts")
        })?;
        Ok(Npm {
            runner: self.runner,
            program,
        })
    }

    /// The npm that a terminal would run. A Node that Scoop has just installed isn't on this process's
    /// Path yet.
    fn find_npm(&self) -> Option<PathBuf> {
        let path = (self.var)("PATH").unwrap_or_default();
        let on_path = std::env::split_paths(&path).collect::<Vec<_>>();
        let apps = self.setup().map(|setup| setup.root.join("apps"));
        let in_scoop = NODE.map(|app| Some(apps.as_ref().ok()?.join(app).join("current")));
        let folders = on_path.into_iter().chain(in_scoop.into_iter().flatten());
        let mut programs = folders.map(|folder| folder.join("npm.cmd"));
        programs.find(|program| program.is_file())
    }
}

fn unusable(manager: Manager, error: &anyhow::Error) -> Problem {
    let message = format!("{error:#}");
    let message = message.strip_prefix(&format!("{manager}: "));
    Problem {
        manager,
        name: "nothing is changed".into(),
        message: redact(message.unwrap_or(&format!("{error:#}"))),
    }
}

fn kept<T>(manager: Manager, plan: Result<T>, unread: &mut Vec<Problem>) -> Option<T> {
    plan.map_err(|e| unread.push(unusable(manager, &e))).ok()
}

#[cfg(test)]
mod tests;
