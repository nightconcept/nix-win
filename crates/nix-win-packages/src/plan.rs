use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use anyhow::{Result, bail};
use serde::{Deserialize, Serialize};

use crate::redact;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Manager {
    Scoop,
    Winget,
    Npm,
}

impl fmt::Display for Manager {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Scoop => "scoop",
            Self::Winget => "winget",
            Self::Npm => "npm",
        })
    }
}

/// Why a state is being applied. A rollback never deletes an app's data.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Activation {
    Switch,
    Rollback,
}

/// One line of a plan. `source` is the Scoop bucket or the winget source.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Change {
    pub manager: Manager,
    pub name: String,
    pub source: Option<String>,
    #[serde(flatten)]
    pub action: Action,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(
    tag = "action",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum Action {
    /// Put a Scoop bucket at its locked commit; `from` is `None` when the bucket is added.
    Pin {
        from: Option<String>,
        to: String,
    },
    Install {
        version: Option<String>,
        needed_by: Option<String>,
    },
    Update {
        from: String,
        to: String,
    },
    Downgrade {
        from: String,
        to: String,
    },
    /// Replace a Scoop app that came from somewhere other than its declared bucket.
    Reinstall {
        from: String,
        to: String,
    },
    /// Link the installed version again after an update that stopped half way.
    Repair {
        version: String,
    },
    Hold,
    Unhold,
    Uninstall,
    /// Delete the app's saved data. Always follows the app's `Uninstall`.
    Purge,
    /// Nothing is done, and the reason is worth showing.
    Leave {
        why: String,
    },
}

impl Change {
    pub fn is_change(&self) -> bool {
        !matches!(self.action, Action::Leave { .. })
    }
}

fn short(commit: &str) -> &str {
    commit.get(..8).unwrap_or(commit)
}

impl fmt::Display for Change {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let name = &self.name;
        write!(f, "{}: ", self.manager)?;
        let source = |f: &mut fmt::Formatter<'_>| match &self.source {
            Some(source) => write!(f, " from {source}"),
            None => Ok(()),
        };
        match &self.action {
            Action::Pin { from: None, to } => write!(f, "add bucket {name} at {}", short(to)),
            Action::Pin {
                from: Some(from),
                to,
            } => write!(f, "move bucket {name} {} -> {}", short(from), short(to)),
            Action::Install { version, needed_by } => {
                write!(f, "install {name}")?;
                if let Some(version) = version {
                    write!(f, " {version}")?;
                }
                source(f)?;
                match needed_by {
                    Some(app) => write!(f, " (needed by {app})"),
                    None => Ok(()),
                }
            }
            Action::Update { from, to } => write!(f, "update {name} {from} -> {to}"),
            Action::Downgrade { from, to } => write!(f, "downgrade {name} {from} -> {to}"),
            Action::Reinstall { from, to } => {
                write!(f, "reinstall {name} {from} -> {to}")?;
                source(f)
            }
            Action::Repair { version } => write!(f, "repair {name} {version}"),
            Action::Hold => write!(f, "hold {name}"),
            Action::Unhold => write!(f, "unhold {name}"),
            Action::Uninstall => write!(f, "uninstall {name}"),
            Action::Purge => write!(f, "delete the saved data of {name}"),
            Action::Leave { why } => write!(f, "leave {name}: {why}"),
        }
    }
}

/// Something that is not as declared, with the app and manager it is about.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Problem {
    pub manager: Manager,
    pub name: String,
    pub message: String,
}

impl Problem {
    pub(crate) fn new(manager: Manager, name: &str, message: &str) -> Self {
        Self {
            manager,
            name: redact(name),
            message: redact(message),
        }
    }
}

impl fmt::Display for Problem {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}: {}", self.manager, self.name, self.message)
    }
}

/// What a manager's `compare` found. Each manager wraps it in a type of its own, such as
/// [`npm::Plan`](crate::npm::Plan), which is all that its `apply` takes.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Plan {
    pub changes: Vec<Change>,
    /// What can't be put as declared this time. The rest of the plan still applies.
    pub problems: Vec<Problem>,
}

impl Plan {
    /// False when everything is already as declared.
    pub fn has_changes(&self) -> bool {
        self.changes.iter().any(Change::is_change)
    }

    /// What the record of these changes will be if all of them work.
    pub fn expected(&self) -> AppRecord {
        let mut record = AppRecord::default();
        for change in &self.changes {
            match change.action {
                Action::Install { .. } => record.add(change),
                Action::Uninstall => record.remove(change),
                _ => {}
            }
        }
        record
    }

    pub(crate) fn push(
        &mut self,
        manager: Manager,
        name: &str,
        source: Option<&str>,
        action: Action,
    ) {
        let action = match action {
            Action::Leave { why } => Action::Leave { why: redact(&why) },
            action => action,
        };
        self.changes.push(Change {
            manager,
            name: name.into(),
            source: source.map(Into::into),
            action,
        });
    }

    pub(crate) fn problem(&mut self, manager: Manager, name: &str, message: impl AsRef<str>) {
        let problem = Problem::new(manager, name, message.as_ref());
        self.problems.push(problem);
    }
}

/// Which apps one `apply` brought to the PC and which it took away, what they needed included.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AppRecord {
    added: BTreeSet<(Manager, String)>,
    removed: BTreeSet<(Manager, String)>,
}

impl AppRecord {
    fn key(change: &Change) -> (Manager, String) {
        let name = match change.manager {
            Manager::Npm => change.name.clone(),
            Manager::Scoop | Manager::Winget => change.name.to_lowercase(),
        };
        (change.manager, name)
    }

    pub(crate) fn add(&mut self, change: &Change) {
        self.added.insert(Self::key(change));
    }

    pub(crate) fn remove(&mut self, change: &Change) {
        self.removed.insert(Self::key(change));
    }

    /// Take over what a change, or an attempt at one, has done: whether its app is on the PC now.
    pub(crate) fn note(&mut self, change: &Change, is_there: bool) {
        match (&change.action, is_there) {
            (Action::Install { .. }, true) => self.add(change),
            (Action::Install { .. }, false) | (_, true) => {}
            (_, false) => self.remove(change),
        }
    }

    pub(crate) fn forget_added(&mut self, change: &Change) {
        self.added.remove(&Self::key(change));
    }

    pub fn merge(&mut self, other: Self) {
        self.added.extend(other.added);
        self.removed.extend(other.removed);
    }

    /// The apps of `manager` that weren't on the PC before the first of `records`, and that nix-win put
    /// there last. The records are in the order they were made.
    ///
    /// An app whose first change is a removal was there before. One whose last change is a removal was
    /// installed by hand if it is there now.
    pub fn added_since(records: &[Self], manager: Manager) -> Vec<String> {
        let mut first_and_last = BTreeMap::new();
        for record in records {
            for (apps, is_added) in [(&record.added, true), (&record.removed, false)] {
                for (_, name) in apps.iter().filter(|(of, _)| *of == manager) {
                    let seen = first_and_last.entry(name).or_insert((is_added, is_added));
                    seen.1 = is_added;
                }
            }
        }
        let ours = first_and_last
            .into_iter()
            .filter(|(_, seen)| *seen == (true, true));
        ours.map(|(name, _)| name.clone()).collect()
    }
}

/// What `apply` did.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Report {
    /// The changes that worked.
    pub done: Vec<Change>,
    pub problems: Vec<Problem>,
    /// Also has the apps whose install ended in a problem, but left them on the PC.
    pub apps: AppRecord,
}

impl Report {
    pub(crate) fn begin(plan: &Plan) -> Self {
        Self {
            problems: plan.problems.clone(),
            ..Self::default()
        }
    }

    pub(crate) fn problem(&mut self, manager: Manager, name: &str, error: &anyhow::Error) {
        let problem = Problem::new(manager, name, &format!("{error:#}"));
        self.problems.push(problem);
    }

    pub(crate) fn record(&mut self, change: &Change, result: Result<()>) -> bool {
        match result {
            Ok(()) => self.done.push(change.clone()),
            Err(error) => {
                self.problem(change.manager, &change.name, &error);
                return false;
            }
        }
        true
    }

    pub fn merge(&mut self, other: Self) {
        self.done.extend(other.done);
        self.problems.extend(other.problems);
        self.apps.merge(other.apps);
    }

    /// An error with one line per problem, each naming its manager and app. Leaves the report whole, since
    /// what worked counts then too.
    pub fn outcome(&self) -> Result<()> {
        if self.problems.is_empty() {
            return Ok(());
        }
        let lines: Vec<_> = self.problems.iter().map(ToString::to_string).collect();
        bail!(lines.join("\n"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_apps_that_were_not_there_and_came_from_nix_win_were_added() {
        let record = |added: &[&str], removed: &[&str]| {
            let apps = |names: &[&str]| {
                let apps = names.iter().map(|name| (Manager::Npm, name.to_string()));
                apps.collect::<BTreeSet<_>>()
            };
            AppRecord {
                added: apps(added),
                removed: apps(removed),
            }
        };
        let records = [
            record(&["new", "tried"], &["back", "gone"]),
            record(&["back"], &["tried"]),
            record(&["more"], &[]),
        ];
        let kept = serde_json::to_string(&records).unwrap();
        let records: Vec<AppRecord> = serde_json::from_str(&kept).unwrap();
        assert_eq!(
            AppRecord::added_since(&records, Manager::Npm),
            ["more", "new"]
        );
        assert_eq!(AppRecord::added_since(&records, Manager::Scoop), [""; 0]);
        assert_eq!(AppRecord::added_since(&[], Manager::Npm), [""; 0]);
    }
}
