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

mod nodes;
mod of_a_switch;
mod trial;
mod versions;
mod wanted;

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, anyhow, bail};
use nix_win_packages::npm::Npm;
use nix_win_packages::scoop::{Scoop, Setup};
use nix_win_packages::winget::{SystemApps, Winget};
use nix_win_packages::{
    Action, Activation, Change, Manager, Plan, Problem, Report, Runner, npm, redact, scoop, winget,
};

use crate::run_lock::Held;
use nodes::{Nodes, is_node};

pub use nix_win_packages::AppRecord;
pub(crate) use of_a_switch::Managers;
pub use versions::Updated;
pub use wanted::Wanted;

/// The kinds of plan entry that belong here.
pub const KINDS: [&str; 4] = ["npm", "package", "scoop", "winget"];

const WINGET: &str = "winget.exe";

/// Why the apps are compared.
#[derive(Debug, Clone, Copy)]
pub enum Goal<'a> {
    Switch,
    /// Go back to an older generation. `since` has the record of each `apply` after it, oldest first. Of
    /// the apps that generation doesn't declare, those that nix-win installed since are uninstalled, and
    /// all others stay, whatever cleanup is. Scoop deletes no data then.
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
    /// With the npm that is used now and won't be after Scoop's step. It only removes, and goes first.
    npm_before: Option<OfNpm>,
    npm: Option<OfNpm>,
    /// Scoop has to install npm first, so what is there and what would change is unknown.
    npm_later: Option<npm::Desired>,
    nodes: Nodes,
    /// An npm is used now, and another takes its place.
    is_replaced: bool,
    /// The packages of the one that is used now.
    had: BTreeSet<String>,
    /// Managers that can't be read, so nothing of theirs is changed.
    unread: Vec<Problem>,
    gone: Vec<(Manager, String)>,
    /// What a trial can't keep in its folder.
    leaks: Option<&'static str>,
}

/// What to change with one `npm.cmd`.
#[derive(Debug)]
struct OfNpm {
    program: PathBuf,
    plan: npm::Plan,
}

impl Changes {
    fn plans(&self) -> impl Iterator<Item = &Plan> {
        let scoop = self.scoop.as_deref();
        let winget = self.winget.as_deref();
        let npm = [&self.npm_before, &self.npm].into_iter().flatten();
        let npm = npm.map(|npm| &*npm.plan);
        [scoop, winget].into_iter().flatten().chain(npm)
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
        let npm =
            [&self.npm_before, &self.npm].map(|npm| npm.as_ref().map(|npm| npm.plan.expected()));
        let npm_later = self.npm_later.as_ref();
        let npm_later = npm_later.map(npm::Desired::expected_unread);
        let all = [scoop, winget].into_iter().chain(npm).chain([npm_later]);
        for apps in all.flatten() {
            record.merge(apps);
        }
        for name in self.were_there(&record, |_| true) {
            record.note_was_there(Manager::Npm, &name, None);
        }
        record
    }

    /// The npm packages that were there before and that a change of Node moves or deletes. `is_gone` tells
    /// whether a Node is uninstalled.
    fn were_there(&self, record: &AppRecord, is_gone: impl Fn(&str) -> bool) -> BTreeSet<String> {
        let going = self.nodes.going.iter();
        let deleted = going.filter(|leaving| leaving.with_data && is_gone(&leaving.name));
        let moved = self
            .had
            .iter()
            .filter(|name| record.has(Manager::Npm, name));
        let deleted = deleted.flat_map(|leaving| &leaving.packages);
        moved.chain(deleted).cloned().collect()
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
        let removals = self.npm_before.iter().flat_map(|npm| &npm.plan.changes);
        let removals = removals.filter(|change| change.action == Action::Uninstall);
        let removed = removals.map(|change| change.name.as_str()).collect();
        let used_next = self.npm_later.as_ref().map(|desired| &desired.packages[..]);
        lines.extend(self.nodes.lines(&removed, used_next.unwrap_or_default()));
        if let Some(desired) = &self.npm_later {
            let packages = desired.packages.iter();
            let packages = packages.map(|package| format!("{} {}", package.name, package.version));
            let packages: Vec<_> = packages.collect();
            let mut line = match self.nodes.coming.last() {
                Some(coming) if self.is_replaced => format!(
                    "npm: {coming} has packages of its own, and which is unknown until Scoop has \
                     installed it"
                ),
                _ => "npm: leave all packages: what is installed is unknown until Scoop has installed \
                      Node"
                    .to_string(),
            };
            if !packages.is_empty() {
                line += &format!("; then it will have {}", packages.join(", "));
            }
            if desired.cleanup != npm::Cleanup::None || !desired.retired.is_empty() {
                line += "; what would be removed can't be listed yet, and stays until the next run";
            }
            lines.push(line);
        }
        lines.extend(self.leaks.map(Into::into));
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

    /// Why nothing of a manager may be changed that would write to these places.
    fn why_not<'p>(&self, places: impl IntoIterator<Item = &'p PathBuf>) -> Option<anyhow::Error> {
        let folder = self.only_in.as_ref()?;
        let mut places = places.into_iter();
        let outside = places.find(|place| !trial::is_in(place, folder))?;
        Some(anyhow!(
            "NIX_WIN_CACHE is set, and this isn't in that folder: {}",
            outside.display()
        ))
    }

    fn why_not_scoop(&self, setup: &Setup) -> Option<anyhow::Error> {
        let parts = ["apps", "buckets", "persist", "shims"].map(|part| setup.root.join(part));
        let places = [&setup.root, &setup.config, &setup.global, &setup.cache];
        self.why_not(places.into_iter().chain(&parts))
    }

    /// Clean up what a killed run left behind besides its apps, which `apply` does too.
    pub fn clean_up(&self) -> Result<()> {
        let scoop = self.scoop(&[])?;
        match self.why_not_scoop(&scoop.setup) {
            None => scoop.clean_up(),
            Some(_) => Ok(()),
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
        if let Some(plan) = &mut changes.scoop {
            changes.nodes = self.nodes_of(plan);
            let is_in = |setup| self.why_not_scoop(&setup).is_none();
            if self.only_in.is_some() && plan.has_changes() && self.setup().is_ok_and(is_in) {
                changes.leaks = Some(
                    "scoop: NIX_WIN_CACHE doesn't hold back what Scoop does to your own Path, \
                     variables and Start menu",
                );
            }
        }
        if let Some(desired) = &wanted.winget {
            let winget = self.winget();
            let plan = winget
                .read(desired)
                .and_then(|observed| winget::compare(desired, &observed))
                .map(|plan| winget.without_unavailable(plan));
            changes.winget = kept(Manager::Winget, plan, &mut changes.unread);
        }
        if let Some(desired) = &wanted.npm
            && let Err(error) = self.compare_npms(desired, &mut changes)
        {
            changes.unread.push(unusable(Manager::Npm, &error));
        }
        changes
    }

    /// Compare with the npm that is used once Scoop is done, or leave that for later when it isn't there
    /// yet. What came with the npm that is used now, when that is another, is removed there.
    fn compare_npms(&self, desired: &npm::Desired, changes: &mut Changes) -> Result<()> {
        const TOO: &str =
            "another Node has it too, and it is unknown if nix-win installed it there";
        // What an install that failed before left of a Node that comes is no npm to use.
        let now = self.find_npm(&|node| changes.nodes.comes(node));
        // A new Node of Scoop's goes before its others in the Path of a new terminal.
        let is_scoops = now.as_ref().is_none_or(|now| self.node_of(now).is_some());
        let comes = is_scoops && !changes.nodes.coming.is_empty();
        let next = match comes || now.is_none() {
            true => None,
            false => self.find_npm(&|node| {
                changes.nodes.comes(node) || changes.nodes.leaving(node).is_some()
            }),
        };
        let is_later = comes || now.is_none() && changes.brings_npm();
        let mut desired = desired.clone();
        if let Some(now) = now.filter(|now| next.as_ref() != Some(now)) {
            changes.is_replaced = true;
            let npm = self.npm_at(now.clone());
            let observed = npm.read()?;
            changes.had = observed.packages.iter().map(|p| p.name.clone()).collect();
            let node = self.node_of(&now).unwrap_or_default();
            let left = match changes.nodes.leaving(&node) {
                Some(_) => Default::default(),
                None => desired.left.clone(),
            };
            let retired = std::mem::take(&mut desired.retired);
            let too = retired.iter().map(|name| (name.clone(), TOO.into()));
            desired.left.extend(too);
            let only_removes = npm::Desired {
                retired,
                left,
                ..npm::Desired::default()
            };
            changes.npm_before = Some(OfNpm {
                plan: npm::compare(&only_removes, &observed)?,
                program: now,
            });
            if next.is_none() && !is_later {
                if !desired.packages.is_empty() {
                    bail!(
                        "npm goes with {node}; the packages of the config need a Node, such as the \
                         Scoop app main/nodejs-lts"
                    );
                }
                return Ok(());
            }
        }
        // Without npm, there is nothing of an older generation to leave.
        let only_leaves =
            desired.packages.is_empty() && desired.retired.is_empty() && !desired.left.is_empty();
        if is_later {
            changes.npm_later = Some(desired);
        } else if next.is_some() || !only_leaves {
            let program = next.map_or_else(|| self.npm().map(|npm| npm.program), Ok)?;
            let plan = self.compare_npm(&desired, &program)?;
            changes.npm = Some(OfNpm { program, plan });
        }
        Ok(())
    }

    /// Carry out the changes, and `say` each step before it starts. What fails doesn't stop the rest, and
    /// there is a problem for each app that isn't as declared. The record is what happened all the same:
    /// keep it with the generation before you look at the problems.
    pub fn apply(&self, changes: &Changes, say: &dyn Fn(&str)) -> (AppRecord, Vec<Problem>) {
        let mut report = Report {
            problems: changes.unread.clone(),
            ..Report::default()
        };
        if let Some(npm) = &changes.npm_before {
            report.merge(self.apply_npm(npm, say));
        }
        if let Some(plan) = &changes.scoop {
            match self.scoop(&changes.private_hosts) {
                Ok(scoop) => report.merge(match self.why_not_scoop(&scoop.setup) {
                    Some(why) => not_changed(Manager::Scoop, plan, &why),
                    None => scoop.apply_unless(plan, say, &|app, failed| {
                        self.refuse_node(&changes.nodes, app, failed)
                    }),
                }),
                Err(e) => report.problems.push(unusable(Manager::Scoop, &e)),
            }
        }
        if let Some(plan) = &changes.winget {
            // Its apps are in Windows' own places.
            let why = anyhow!("NIX_WIN_CACHE is set, and winget's apps are never in that folder");
            report.merge(match &self.only_in {
                None => self.winget().apply(plan, say),
                Some(_) => not_changed(Manager::Winget, plan, &why),
            });
        }
        let later = changes.npm_later.as_ref();
        let later =
            later.map(|desired| self.compare_later(desired, &changes.nodes, &report.done, say));
        match later.transpose() {
            Ok(later) => {
                let npm = later.as_ref().or(changes.npm.as_ref());
                report.merge(npm.map_or_else(Report::default, |npm| self.apply_npm(npm, say)));
                self.note_moved(changes, npm, &mut report.apps);
            }
            Err(e) => {
                report.problems.push(unusable(Manager::Npm, &e));
                self.note_moved(changes, None, &mut report.apps);
            }
        }
        (report.apps, report.problems)
    }

    /// The packages that a change of Node moved were there before, so nix-win didn't bring them. Those
    /// that it deleted, and that the next npm doesn't have, are gone.
    fn note_moved(&self, changes: &Changes, npm: Option<&OfNpm>, apps: &mut AppRecord) {
        let is_gone = |node: &str| self.npm_of_node(node).is_ok_and(|npm| !npm.is_file());
        let names = changes.were_there(apps, is_gone);
        if names.is_empty() {
            return;
        }
        let now = npm.map(|npm| self.npm_at(npm.program.clone()).read());
        for name in names {
            let is_there = match &now {
                None => Some(false),
                Some(now) => now.as_ref().ok().and_then(|now| now.has(&name)),
            };
            apps.note_was_there(Manager::Npm, &name, is_there);
        }
    }

    fn apply_npm(&self, npm: &OfNpm, say: &dyn Fn(&str)) -> Report {
        let OfNpm { program, plan } = npm;
        let mut npm = self.npm_at(program.clone());
        if self.only_in.is_some() && plan.has_changes() {
            let folder = match npm.global_folder() {
                Ok(folder) => folder,
                Err(e) => return not_changed(Manager::Npm, plan, &e),
            };
            if let Some(why) = self.why_not([program, &folder, &folder.join("node_modules")]) {
                return not_changed(Manager::Npm, plan, &why);
            }
            // It stays that one, whatever becomes of npm's settings meanwhile.
            let folder = folder.display().to_string();
            npm.env.push(("npm_config_prefix".into(), folder));
        }
        npm.apply(plan, say)
    }

    /// The npm that Scoop has just brought, by what it reported in `done`, or the one that is there when it
    /// didn't come. A package that it has and that would be removed wasn't listed before the run, so it stays.
    fn compare_later(
        &self,
        desired: &npm::Desired,
        nodes: &Nodes,
        done: &[Change],
        say: &dyn Fn(&str),
    ) -> Result<OfNpm> {
        let has_come = |node: &str| {
            let mut done = done.iter();
            done.any(|change| {
                change.manager == Manager::Scoop
                    && matches!(change.action, Action::Install { .. })
                    && change.name.eq_ignore_ascii_case(node)
            })
        };
        let mut come = nodes.coming.iter().rev().filter(|node| has_come(node));
        let program = match (come.next(), nodes.coming.last()) {
            (Some(node), _) => self.npm_of_node(node)?,
            (None, None) => self.npm()?.program,
            (None, Some(node)) => self.find_npm(&|node| nodes.comes(node)).with_context(|| {
                format!("{node} couldn't be installed, and there is no other npm")
            })?,
        };
        let plan = self.compare_npm(desired, &program)?.without_removals();
        let left = plan.changes.iter().filter(|change| !change.is_change());
        left.for_each(|change| say(&change.to_string()));
        Ok(OfNpm { program, plan })
    }

    fn compare_npm(&self, desired: &npm::Desired, program: &Path) -> Result<npm::Plan> {
        let npm = self.npm_at(program.into());
        let plan = npm::compare(desired, &npm.read()?)?;
        Ok(npm.without_unavailable(plan))
    }

    fn npm_at(&self, program: PathBuf) -> Npm<'_> {
        let mut env = Vec::new();
        // The scripts of a package run the first `node` in the Path. This terminal may have none there yet,
        // or another one.
        if let Some(node) = self.folder_of_node(&program) {
            let path = (self.var)("PATH").unwrap_or_default();
            env.push(("PATH".into(), format!("{};{path}", node.display())));
        }
        // npm writes to its cache also when it only looks.
        if self.only_in.is_some() {
            let cache = self.scratch.join("npm-cache").display().to_string();
            env.push(("npm_config_cache".into(), cache));
        }
        Npm {
            runner: self.runner,
            program,
            env,
        }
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
        let program = self.find_npm(&|_| false).ok_or_else(|| {
            anyhow!("npm isn't on this PC; Node brings it, such as the Scoop app main/nodejs-lts")
        })?;
        Ok(self.npm_at(program))
    }

    /// The npm that this terminal would run without the Nodes of Scoop's to pass over, and without those
    /// whose install didn't end. A Node that Scoop has just installed isn't on this process's Path yet.
    fn find_npm(&self, pass_over: &dyn Fn(&str) -> bool) -> Option<PathBuf> {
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
        programs.find(|program| {
            let node = self.node_of(program);
            program.is_file()
                && node.is_none_or(|node| self.is_installed(&node) && !pass_over(&node))
        })
    }
}

/// In place of an `apply` that [`Packages::only_in`] forbids.
fn not_changed(manager: Manager, plan: &Plan, why: &anyhow::Error) -> Report {
    let problem = plan.has_changes().then(|| unusable(manager, why));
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
