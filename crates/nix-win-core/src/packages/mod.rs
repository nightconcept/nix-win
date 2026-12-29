//! Scoop, winget and npm apps, for commands that hold a plan.
//!
//! Each manager is compared and applied as a whole, unlike the kinds with an [`Applier`]: what happens to
//! one app depends on all that are declared.
//!
//! 1. [`Wanted::of_plan`] takes what a plan declares.
//! 2. [`Packages::compare`] reads the PC and gives the [`Changes`], for a switch or a rollback. A dry run
//!    ends here.
//! 3. Keep [`Changes::expected`] with the new generation, for when the run is killed.
//! 4. [`Packages::apply`] carries them out. Call it without changes too: it also cleans up what a killed
//!    run left. Keep the [`AppRecord`] it gives in place of the expected one, also when it gives problems.
//!
//! `of_a_switch` does these steps for the engine.
//!
//! A generation can be applied more than once, and each time adds a record. A rollback needs all that were
//! made since the older generation was the current one.
//!
//! [`Applier`]: crate::kinds::Applier

mod of_a_switch;
mod versions;
mod wanted;

use std::path::{Path, PathBuf};

use anyhow::{Result, anyhow};
use nix_win_packages::npm::Npm;
use nix_win_packages::scoop::{Scoop, Setup};
use nix_win_packages::winget::{SystemApps, Winget};
use nix_win_packages::{
    Action, Activation, Change, Manager, Plan, Problem, Report, Runner, npm, redact, scoop, winget,
};

use crate::run_lock::Held;

pub use nix_win_packages::AppRecord;
pub(crate) use of_a_switch::Managers;
pub use versions::Updated;
pub use wanted::Wanted;

/// The kinds of plan entry that belong here.
pub const KINDS: [&str; 4] = ["npm", "package", "scoop", "winget"];

const WINGET: &str = "winget.exe";

/// Whether a Scoop app brings npm: `nodejs`, `nodejs-lts`, or one such as `nodejs22` from the `versions`
/// bucket.
fn is_node(app: &str) -> bool {
    let app = app.to_ascii_lowercase();
    app.strip_prefix("nodejs")
        .is_some_and(|rest| rest == "-lts" || rest.bytes().all(|b| b.is_ascii_digit()))
}

/// Why the apps are compared.
#[derive(Debug, Clone, Copy)]
pub enum Goal<'a> {
    Switch,
    /// Go back to an older generation. `since` has the record of each `apply` after it, oldest first. Of
    /// the apps that generation doesn't declare, those that nix-win installed since are uninstalled, and
    /// all others stay, whatever cleanup is. No app's data is deleted.
    Rollback {
        since: &'a [AppRecord],
    },
}

/// The package managers of this PC.
pub struct Packages<'a> {
    runner: &'a dyn Runner,
    windows: SystemApps<'a>,
    /// Looks up an environment variable.
    var: &'a dyn Fn(&str) -> Option<String>,
    scratch: PathBuf,
    /// Leave every manager alone that isn't in this folder.
    only_in: Option<PathBuf>,
}

/// What `apply` would do, and what isn't as declared.
#[derive(Debug, Default)]
pub struct Changes {
    scoop: Option<scoop::Plan>,
    private_hosts: Vec<scoop::PrivateHost>,
    winget: Option<winget::Plan>,
    npm: Option<npm::Plan>,
    /// Scoop has to install npm first, so what is there and what would change is unknown.
    npm_later: Option<npm::Desired>,
    /// Managers that can't be read, so nothing of theirs is changed.
    unread: Vec<Problem>,
    gone: Vec<(Manager, String)>,
}

impl Changes {
    fn plans(&self) -> impl Iterator<Item = &Plan> {
        let scoop = self.scoop.as_deref();
        let winget = self.winget.as_deref();
        [scoop, winget, self.npm.as_deref()].into_iter().flatten()
    }

    pub fn has_changes(&self) -> bool {
        let is_unread = self.winget.as_ref().is_some_and(winget::Plan::needs_terms);
        is_unread || self.plans().any(Plan::has_changes)
    }

    /// What to keep with the generation while `apply` runs. The record that `apply` gives replaces it. It
    /// has the changes as planned only, so a rollback leaves those apps and names them.
    pub fn expected(&self) -> AppRecord {
        let mut record = AppRecord::default();
        let scoop = self.scoop.as_ref().map(scoop::Plan::expected);
        let winget = self.winget.as_ref().map(|plan| plan.expected());
        let npm = self.npm.as_ref().map(|plan| plan.expected());
        let npm_later = self.npm_later.as_ref();
        let npm_later = npm_later.map(npm::Desired::expected_unread);
        for apps in [scoop, winget, npm, npm_later].into_iter().flatten() {
            record.merge(apps);
        }
        record
    }

    /// Whether npm goes with the Node that Scoop uninstalls.
    fn loses_npm(&self) -> bool {
        let changes = self.scoop.iter().flat_map(|plan| &plan.changes);
        let mut node = changes.filter(|change| is_node(&change.name) && change.is_change());
        let first = node.next().map(|change| &change.action);
        first == Some(&Action::Uninstall) && node.all(|change| change.action == Action::Uninstall)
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
        if let Some(desired) = &self.npm_later {
            let packages = desired.packages.iter();
            let packages = packages.map(|package| format!("{} {}", package.name, package.version));
            let packages: Vec<_> = packages.collect();
            let mut line = "npm: leave all packages: what is installed is unknown until Scoop has \
                            installed Node"
                .to_string();
            if !packages.is_empty() {
                line += &format!("; then it will have {}", packages.join(", "));
            }
            if desired.cleanup != npm::Cleanup::None || !desired.retired.is_empty() {
                line += "; what would be removed can't be listed yet, and stays until the next run";
            }
            lines.push(line);
        }
        lines.extend(self.gone.iter().map(|(manager, name)| {
            format!(
                "{manager}: {name} was there, and nix-win uninstalled it since. That generation doesn't \
                 declare it, so nix-win doesn't install it again"
            )
        }));
        lines
    }

    /// Whether Scoop is about to install a Node, declared or as a need.
    fn brings_npm(&self) -> bool {
        let mut changes = self.scoop.iter().flat_map(|plan| &plan.changes);
        changes.any(|change| {
            let goes = change.action == Action::Uninstall;
            is_node(&change.name) && change.is_change() && !goes
        })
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
        _held: &'a Held,
    ) -> Self {
        Self {
            runner,
            windows: SystemApps { runner },
            var,
            scratch: cache.join("packages"),
            only_in: None,
        }
    }

    /// Change nothing of a manager outside of `folder`. Its apps are read all the same.
    pub fn only_in(self, folder: Option<PathBuf>) -> Self {
        Self {
            only_in: folder,
            ..self
        }
    }

    fn may_change(&self, places: &[&Path]) -> bool {
        let is_in = |folder: &PathBuf| places.iter().all(|place| place.starts_with(folder));
        self.only_in.as_ref().is_none_or(is_in)
    }

    /// Clean up what a killed run left behind besides its apps, which `apply` does too.
    pub fn clean_up(&self) -> Result<()> {
        let scoop = self.scoop(&[])?;
        match self.may_change(&[&scoop.setup.config]) {
            true => scoop.clean_up(),
            false => Ok(()),
        }
    }

    /// Read the PC and compare. Changes nothing but nix-win's own folder. A manager that can't be read is
    /// a problem and doesn't stop the others. When winget's terms aren't accepted yet, that is a line, and
    /// `apply` accepts them and compares then.
    pub fn compare(&self, wanted: &Wanted, goal: Goal) -> Changes {
        let (wanted, activation) = match goal {
            Goal::Switch => (wanted.clone(), Activation::Switch),
            Goal::Rollback { since } => (wanted.clone().going_back(since), Activation::Rollback),
        };
        let mut changes = Changes {
            private_hosts: wanted.private_hosts.clone(),
            gone: wanted.gone.clone(),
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
        // Without npm, there is nothing of an older generation to leave.
        let only_leaves = |desired: &npm::Desired| {
            desired.packages.is_empty() && desired.retired.is_empty() && !desired.left.is_empty()
        };
        let npm = wanted.npm.as_ref();
        let npm = npm.filter(|desired| self.find_npm().is_some() || !only_leaves(desired));
        if let Some(desired) = npm {
            if self.find_npm().is_none() && changes.brings_npm() {
                changes.npm_later = Some(desired.clone());
            } else {
                let plan = self.compare_npm(desired);
                changes.npm = kept(Manager::Npm, plan, &mut changes.unread);
            }
        }
        changes
    }

    /// Carry out the changes, and `say` each step before it starts. What fails doesn't stop the rest, and
    /// there is a problem for each app that isn't as declared. The record is what happened all the same:
    /// keep it with the generation before you look at the problems.
    pub fn apply(&self, changes: &Changes, say: &dyn Fn(&str)) -> (AppRecord, Vec<Problem>) {
        let mut report = Report {
            problems: changes.unread.clone(),
            ..Report::default()
        };
        let npm_first = changes.loses_npm();
        if npm_first {
            report.merge(self.apply_npm(changes, say));
        }
        if let Some(plan) = &changes.scoop {
            match self.scoop(&changes.private_hosts) {
                Ok(scoop) if !self.may_change(&[&scoop.setup.root, &scoop.setup.config]) => {
                    report.merge(not_changed(Manager::Scoop, plan));
                }
                Ok(scoop) => report.merge(scoop.apply(plan, say)),
                Err(e) => report.problems.push(unusable(Manager::Scoop, &e)),
            }
        }
        if let Some(plan) = &changes.winget {
            // Its apps are in Windows' own places.
            report.merge(match &self.only_in {
                None => self.winget().apply(plan, say),
                Some(_) => not_changed(Manager::Winget, plan),
            });
        }
        if !npm_first {
            report.merge(self.apply_npm(changes, say));
        }
        (report.apps, report.problems)
    }

    fn apply_npm(&self, changes: &Changes, say: &dyn Fn(&str)) -> Report {
        let npm = match &changes.npm_later {
            Some(desired) => self
                .compare_npm(desired)
                .map(|plan| Some(plan.without_removals())),
            None => Ok(None),
        };
        let applied = npm.and_then(|later| {
            let plan = later.as_ref().or(changes.npm.as_ref());
            plan.map(|plan| {
                let npm = self.npm()?;
                Ok(match self.may_change(&[&npm.program]) {
                    true => npm.apply(plan, say),
                    false => not_changed(Manager::Npm, plan),
                })
            })
            .transpose()
        });
        match applied {
            Ok(applied) => applied.unwrap_or_default(),
            Err(e) => Report {
                problems: vec![unusable(Manager::Npm, &e)],
                ..Report::default()
            },
        }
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
        let scoop = self.setup().ok();
        let folders = scoop.iter().flat_map(|setup| [&setup.root, &setup.global]);
        Winget {
            scoop_apps: folders.map(|folder| folder.join("apps")).collect(),
            runner: self.runner,
            windows: &self.windows,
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
        let apps = apps.and_then(|apps| Ok(std::fs::read_dir(apps)?));
        let apps = apps.into_iter().flatten().flatten();
        let mut in_scoop: Vec<_> = apps
            .filter(|app| is_node(&app.file_name().to_string_lossy()))
            .map(|app| app.path().join("current"))
            .collect();
        in_scoop.sort();
        let folders = on_path.into_iter().chain(in_scoop);
        let mut programs = folders.map(|folder| folder.join("npm.cmd"));
        programs.find(|program| program.is_file())
    }
}

/// In place of an `apply` that [`Packages::only_in`] forbids.
fn not_changed(manager: Manager, plan: &Plan) -> Report {
    let why = anyhow!("NIX_WIN_CACHE is set, so only a manager in that folder is changed");
    let problem = plan.has_changes().then(|| unusable(manager, &why));
    Report {
        problems: plan.problems.iter().cloned().chain(problem).collect(),
        ..Report::default()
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
