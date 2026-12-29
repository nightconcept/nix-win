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

use std::collections::{BTreeMap, BTreeSet};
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
    /// Scoop's root folder, as [`Packages::known_root`] writes it.
    scoop_root: Option<String>,
    /// The apps that nix-win installed in another root and that aren't in this one, each with that root.
    scoop_elsewhere: Vec<(String, String)>,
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
    /// Where nix-win installed what a rollback removes.
    npm_folders: BTreeMap<String, BTreeSet<String>>,
    /// The packages that nix-win installed for an npm that isn't used now, each with that global folder.
    npm_elsewhere: Vec<(String, String)>,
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
    /// Its global folder, as [`Packages::known_folder`] writes it. Only asked for when something changes.
    folder: Option<String>,
    plan: npm::Plan,
}

impl OfNpm {
    fn expected(&self) -> AppRecord {
        let mut record = self.plan.expected();
        if let Some(folder) = &self.folder {
            record.note_folder(Manager::Npm, folder);
        }
        record
    }

    fn is_in(&self, folder: &str) -> bool {
        let own = self.folder.as_ref();
        own.is_some_and(|own| own.eq_ignore_ascii_case(folder))
    }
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
        let mut scoop = self.scoop.as_ref().map(scoop::Plan::expected);
        if let (Some(scoop), Some(root)) = (&mut scoop, &self.scoop_root) {
            scoop.note_folder(Manager::Scoop, root);
        }
        let winget = self.winget.as_ref().map(|plan| plan.expected());
        let npm = [&self.npm_before, &self.npm].map(|npm| npm.as_ref().map(OfNpm::expected));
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
        lines.extend(self.scoop_elsewhere.iter().map(|(name, root)| {
            format!(
                "scoop: leave {name}: nix-win installed it in {root}, which isn't the Scoop in use now"
            )
        }));
        lines.extend(self.npm_elsewhere.iter().map(|(name, folder)| {
            format!(
                "npm: leave {name}: nix-win installed it in {folder}, which npm doesn't use now"
            )
        }));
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
        let (mut wanted, activation) = match goal {
            Goal::Switch => (wanted.clone(), Activation::Switch),
            Goal::Rollback { since } => (wanted.clone().going_back(since), Activation::Rollback),
        };
        let mut changes = Changes {
            private_hosts: wanted.private_hosts.clone(),
            gone: wanted.gone.clone(),
            npm_folders: wanted.npm_folders.clone(),
            ..Changes::default()
        };
        if let Some(desired) = wanted.scoop.take() {
            self.compare_scoop(desired, &wanted, activation, &mut changes);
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
                .and_then(|observed| {
                    let is_there = |name: &str| {
                        let mut there = observed.packages.iter();
                        there.any(|package| package.id.eq_ignore_ascii_case(name))
                    };
                    let gone = &mut changes.gone;
                    gone.retain(|(manager, name)| *manager != Manager::Winget || !is_there(name));
                    winget::compare(desired, &observed)
                })
                .map(|plan| winget.without_unavailable(plan));
            changes.winget = kept(Manager::Winget, plan, &mut changes.unread);
        }
        if let Some(desired) = &wanted.npm {
            if let Err(error) = self.compare_npms(desired, &mut changes) {
                changes.unread.push(unusable(Manager::Npm, &error));
            }
            changes.npm_elsewhere = self.npm_elsewhere(desired, &changes);
        }
        changes
    }

    /// Of what a rollback removes, that is only what nix-win installed in the Scoop that is used now.
    fn compare_scoop(
        &self,
        mut desired: scoop::Desired,
        wanted: &Wanted,
        activation: Activation,
        changes: &mut Changes,
    ) {
        let root = self.known_root();
        let is_here = |folder: &String| {
            let mut root = root.iter();
            root.any(|root| root.eq_ignore_ascii_case(folder))
        };
        let roots_of = |name: &String| wanted.scoop_roots.get(name).into_iter().flatten();
        let installed = std::mem::take(&mut desired.retired);
        let is_ours = |name: &String| roots_of(name).any(is_here);
        let (ours, others) = installed.iter().cloned().partition(is_ours);
        desired.retired = ours;
        leave_those(&mut desired.left, others, &wanted.scoop_roots, "Scoop");
        let left = std::mem::take(&mut desired.left).into_iter();
        let left = left.map(|(name, why)| (name.to_ascii_lowercase(), why));
        desired.left = left.collect();

        let plan = self.scoop(&wanted.private_hosts).and_then(|scoop| {
            let observed = scoop.read(&desired)?;
            scoop::compare(&desired, &observed, activation)
        });
        changes.scoop = kept(Manager::Scoop, plan, &mut changes.unread);
        let is_named = |name: &str| {
            let mut plan = changes.scoop.iter().flat_map(|plan| &plan.changes);
            plan.any(|change| change.name.eq_ignore_ascii_case(name) && !change.is_change())
        };
        for name in installed.iter().filter(|name| !is_named(name)) {
            let is_there = |root: &&String| Path::new(root).join("apps").join(name).is_dir();
            let elsewhere = roots_of(name).filter(|root| !is_here(root) && is_there(root));
            let elsewhere = elsewhere.map(|root| (name.clone(), root.clone()));
            changes.scoop_elsewhere.extend(elsewhere);
        }
        changes.scoop_root = root;
    }

    /// Compare with the npm that is used once Scoop is done, or leave that for later when it isn't there
    /// yet. What came with the npm that is used now, when that is another, is removed there.
    fn compare_npms(&self, desired: &npm::Desired, changes: &mut Changes) -> Result<()> {
        let now = self.find_npm(&|_| false);
        // A new Node of Scoop's goes before its others in the Path of a new terminal.
        let is_scoops = now.as_ref().is_none_or(|now| self.node_of(now).is_some());
        let comes = is_scoops && !changes.nodes.coming.is_empty();
        let next = match comes || now.is_none() {
            true => None,
            false => self.find_npm(&|node| changes.nodes.leaving(node).is_some()),
        };
        let is_later = comes || now.is_none() && changes.brings_npm();
        let mut desired = desired.clone();
        if let Some(now) = now.filter(|now| next.as_ref() != Some(now)) {
            changes.is_replaced = true;
            let npm = self.npm_at(now.clone());
            let observed = npm.read()?;
            changes.had = observed.packages.iter().map(|p| p.name.clone()).collect();
            let node = self.node_of(&now).unwrap_or_default();
            let only_removes = npm::Desired {
                packages: Vec::new(),
                cleanup: npm::Cleanup::None,
                ..desired.clone()
            };
            let folders = &changes.npm_folders;
            let mut before = self.compare_npm(&only_removes, folders, now, &observed)?;
            if changes.nodes.leaving(&node).is_some() {
                // What goes with it has a line of its own.
                before.plan = before.plan.without_those_left();
            }
            // What was only installed for this one isn't looked for in the next.
            let in_others = |name: &String| {
                let mut folders = folders.get(name).into_iter().flatten();
                folders.any(|folder| !before.is_in(folder))
            };
            let retired = std::mem::take(&mut desired.retired);
            let (retired, only_here) = retired.into_iter().partition(in_others);
            desired.retired = retired;
            leave_those(&mut desired.left, only_here, folders, GLOBAL_FOLDER);
            changes.npm_before = Some(before);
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
            let npm = self.npm_at(program.clone());
            let observed = npm.read()?;
            let mut next = self.compare_npm(&desired, &changes.npm_folders, program, &observed)?;
            next.plan = npm.without_unavailable(next.plan);
            changes.npm = Some(next);
        }
        Ok(())
    }

    /// Where else nix-win installed what a rollback should remove, and the package still is. Those that a
    /// line of their own names aren't told twice.
    fn npm_elsewhere(&self, desired: &npm::Desired, changes: &Changes) -> Vec<(String, String)> {
        let used: Vec<_> = [&changes.npm_before, &changes.npm]
            .into_iter()
            .flatten()
            .collect();
        let mut elsewhere = Vec::new();
        for name in &desired.retired {
            let is_named = |npm: &&OfNpm| {
                let mut plan = npm.plan.changes.iter();
                plan.any(|change| change.name == *name && !change.is_change())
            };
            for folder in changes.npm_folders.get(name).into_iter().flatten() {
                let node = self.node_of(Path::new(folder)).unwrap_or_default();
                let is_told = used.iter().any(|npm| npm.is_in(folder) || is_named(npm))
                    || changes.nodes.leaving(&node).is_some()
                    || changes.nodes.comes(&node);
                if !is_told && Path::new(folder).join("node_modules").join(name).is_dir() {
                    elsewhere.push((name.clone(), folder.clone()));
                }
            }
        }
        elsewhere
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
                Ok(scoop) => {
                    let is_same = self.known_root() == changes.scoop_root;
                    let is_other =
                        || anyhow!("Scoop isn't in the folder from when the changes were listed");
                    let why = (!is_same).then(is_other);
                    let mut done = match why.or_else(|| self.why_not_scoop(&scoop.setup)) {
                        Some(why) => not_changed(Manager::Scoop, plan, &why),
                        None => scoop.apply_unless(plan, say, &|app, failed| {
                            self.refuse_node(&changes.nodes, app, failed)
                        }),
                    };
                    if let Some(root) = &changes.scoop_root {
                        done.apps.note_folder(Manager::Scoop, root);
                    }
                    report.merge(done);
                }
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
        let later = later.map(|desired| self.compare_later(desired, changes, &report.done, say));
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

    fn apply_npm(&self, of_npm: &OfNpm, say: &dyn Fn(&str)) -> Report {
        let OfNpm {
            program,
            folder: listed_in,
            plan,
        } = of_npm;
        let mut npm = self.npm_at(program.clone());
        let is_same = || self.known_folder(&npm).is_ok_and(|now| of_npm.is_in(&now));
        if listed_in.is_some() && !is_same() {
            let why =
                anyhow!("npm's global folder isn't the one from when the changes were listed");
            return not_changed(Manager::Npm, plan, &why);
        }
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
        let mut report = npm.apply(plan, say);
        if let Some(folder) = listed_in {
            report.apps.note_folder(Manager::Npm, folder);
        }
        report
    }

    /// The npm that Scoop has just brought, by what it reported in `done`, or the one that is there when it
    /// didn't come. A package that it has and that would be removed wasn't listed before the run, so it stays.
    fn compare_later(
        &self,
        desired: &npm::Desired,
        changes: &Changes,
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
        let nodes = &changes.nodes;
        let mut come = nodes.coming.iter().rev().filter(|node| has_come(node));
        let program = match (come.next(), nodes.coming.last()) {
            (Some(node), _) => self.npm_of_node(node)?,
            (None, None) => self.npm()?.program,
            (None, Some(node)) => self.find_npm(&|node| nodes.comes(node)).with_context(|| {
                format!("{node} couldn't be installed, and there is no other npm")
            })?,
        };
        let npm = self.npm_at(program.clone());
        let mut later = self.compare_npm(desired, &changes.npm_folders, program, &npm.read()?)?;
        later.plan = npm.without_unavailable(later.plan.without_removals());
        let left = later.plan.changes.iter();
        let left = left.filter(|change| !change.is_change());
        left.for_each(|change| say(&change.to_string()));
        Ok(later)
    }

    /// Compare with one npm. Of what a rollback removes, that is only what nix-win installed in its global
    /// folder, by `folders`.
    fn compare_npm(
        &self,
        desired: &npm::Desired,
        folders: &BTreeMap<String, BTreeSet<String>>,
        program: PathBuf,
        observed: &npm::Observed,
    ) -> Result<OfNpm> {
        let mut desired = desired.clone();
        let npm = self.npm_at(program.clone());
        let mut of_npm = OfNpm {
            program,
            folder: None,
            plan: npm::compare(&desired, observed)?,
        };
        if !of_npm.plan.has_changes() {
            return Ok(of_npm);
        }
        of_npm.folder = self.known_folder(&npm).ok();
        let is_ours = |name: &String| {
            let mut folders = folders.get(name).into_iter().flatten();
            folders.any(|folder| of_npm.is_in(folder))
        };
        let retired = std::mem::take(&mut desired.retired);
        let (retired, others) = retired.into_iter().partition(is_ours);
        desired.retired = retired;
        if of_npm.folder.is_some() {
            leave_those(&mut desired.left, others, folders, GLOBAL_FOLDER);
        } else {
            let why =
                "npm can't tell its global folder, so it is unknown if nix-win installed it there";
            let others = others.into_iter().map(|name| (name, why.into()));
            desired.left.extend(others);
        }
        of_npm.plan = npm::compare(&desired, observed)?;
        Ok(of_npm)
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

const GLOBAL_FOLDER: &str = "global folder";

/// Leave these in a rollback, because nix-win didn't install the copy that is here. `kind` is what the
/// `folders` are.
fn leave_those(
    left: &mut BTreeMap<String, String>,
    names: Vec<String>,
    folders: &BTreeMap<String, BTreeSet<String>>,
    kind: &str,
) {
    for name in names {
        let why = match folders.get(&name) {
            Some(folders) => {
                let folders: Vec<_> = folders.iter().map(String::as_str).collect();
                format!(
                    "nix-win installed it in {}, and not here",
                    folders.join(" and ")
                )
            }
            None => format!("it is unknown in which {kind} nix-win installed it"),
        };
        left.insert(name, why);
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
