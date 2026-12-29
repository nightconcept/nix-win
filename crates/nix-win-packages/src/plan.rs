use std::collections::BTreeMap;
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
    pub(crate) fn is_install(&self) -> bool {
        matches!(self.action, Action::Install { .. })
    }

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

    /// The record to keep while these changes are carried out. It has them as planned only.
    pub fn expected(&self) -> AppRecord {
        let mut record = AppRecord::default();
        for change in &self.changes {
            record.expect(change);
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

    /// For a plan that is made during a run: take out each removal that isn't in `listed`, the plan that
    /// was shown before the run changed anything. It is a problem then, so that the run isn't taken for
    /// one that did all.
    pub(crate) fn leave_unlisted(&mut self, listed: &[Change]) {
        let changes = std::mem::take(&mut self.changes);
        let (stay, changes) = changes.into_iter().partition(|change| {
            let mut listed = listed.iter();
            let is_same = |other: &Change| {
                other.action == Action::Uninstall && other.name.eq_ignore_ascii_case(&change.name)
            };
            change.action == Action::Uninstall && !listed.any(is_same)
        });
        self.changes = changes;
        let stay: Vec<Change> = stay;
        for change in stay {
            let why = "it stays for now: it was found only after the changes were listed, and the next \
                       run lists and removes it";
            self.problem(change.manager, &change.name, why);
        }
    }
}

/// What became of one app.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
enum Fate {
    Added,
    /// It came with another app, by the manager's own choice.
    AddedBeside,
    Removed,
    /// It wasn't there, and still isn't, so one that is there later came by other hands.
    Absent,
    /// It wasn't there, and was to be installed. What came of that wasn't seen.
    MaybeAdded,
    /// It was there, and was to be changed or removed. What came of that wasn't seen.
    MaybeRemoved,
    /// It was to be installed, and it isn't settled if it was there before.
    Unread,
    /// Windows' own lists showed that its install brought it. Only winget apps have this and the next.
    New,
    /// Its install changed nothing in Windows' own lists.
    Unchanged,
}

/// Which apps one `apply` brought to the PC and which it took away, what they needed included.
///
/// What was only planned is kept apart from what was seen on the PC afterwards.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct AppRecord(BTreeMap<Manager, BTreeMap<String, Fate>>);

/// The same for every way to write one app.
fn key(manager: Manager, name: &str) -> String {
    match manager {
        Manager::Npm => name.into(),
        Manager::Scoop | Manager::Winget => name.to_lowercase(),
    }
}

/// What a list of records says about the undeclared apps of one manager.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Since {
    /// Not on the PC before, and nix-win put them there last.
    pub ours: Vec<String>,
    /// To be left, each with the reason, since it isn't certain that nix-win put them there.
    pub left: BTreeMap<String, String>,
    /// On the PC before, and nix-win took them away last.
    pub gone: Vec<String>,
}

impl AppRecord {
    /// Keeps the name as it is written here, because winget only finds an id in its own case.
    fn set(&mut self, manager: Manager, name: &str, fate: Fate) {
        let apps = self.0.entry(manager).or_default();
        apps.retain(|other, _| key(manager, other) != key(manager, name));
        apps.insert(name.into(), fate);
    }

    /// What is declared of a manager that can only be read during `apply`.
    pub(crate) fn unread<'a>(manager: Manager, names: impl Iterator<Item = &'a String>) -> Self {
        let mut record = Self::default();
        for name in names {
            record.set(manager, name, Fate::Unread);
        }
        record
    }

    fn get(&self, manager: Manager, name: &str) -> Option<Fate> {
        let mut apps = self.0.get(&manager)?.iter();
        let (_, fate) = apps.find(|(other, _)| key(manager, other) == key(manager, name))?;
        Some(*fate)
    }

    pub fn has(&self, manager: Manager, name: &str) -> bool {
        self.get(manager, name).is_some()
    }

    /// Take over what became of an app that was there before the run, in place of what one of its changes
    /// told. Another Node that takes over has it installed as new, though it was there all along. `None`
    /// when it isn't known if it is there now.
    pub fn note_was_there(&mut self, manager: Manager, name: &str, is_there: Option<bool>) {
        if let Some(apps) = self.0.get_mut(&manager) {
            apps.retain(|other, _| key(manager, other) != key(manager, name));
        }
        self.note_changed(manager, name, is_there);
    }

    /// An app that turned up without a change of its own. What its own change did counts for more.
    pub(crate) fn add_beside(&mut self, manager: Manager, name: &str) {
        if matches!(self.get(manager, name), None | Some(Fate::Removed)) {
            self.set(manager, name, Fate::AddedBeside);
        }
    }

    /// A change that is planned.
    pub(crate) fn expect(&mut self, change: &Change) {
        let fate = match change.action {
            // winget can miss an app that is there.
            Action::Install { .. } if change.manager == Manager::Winget => Fate::Unread,
            Action::Install { .. } => Fate::MaybeAdded,
            Action::Reinstall { .. } | Action::Uninstall => Fate::MaybeRemoved,
            // Its installers can take the old version away first.
            Action::Update { .. } | Action::Downgrade { .. }
                if change.manager == Manager::Winget =>
            {
                Fate::MaybeRemoved
            }
            _ => return,
        };
        self.set(change.manager, &change.name, fate);
    }

    /// Take over what became of an app that the plan found on the PC. `None` when that can't be read.
    pub(crate) fn note_changed(&mut self, manager: Manager, name: &str, is_there: Option<bool>) {
        match is_there {
            Some(true) => {}
            Some(false) => self.set(manager, name, Fate::Removed),
            None => self.set(manager, name, Fate::MaybeRemoved),
        }
    }

    /// Take over what became of an app that the plan didn't find on the PC, also when its install failed.
    ///
    /// This is what makes an app nix-win's own: it was seen missing right before nix-win's install, and
    /// there right after it. `None` is for a read that failed, or that could have left the app out.
    pub(crate) fn note_installed(
        &mut self,
        manager: Manager,
        name: &str,
        was_there: Option<bool>,
        is_there: Option<bool>,
    ) {
        let fate = match (was_there, is_there) {
            (Some(true), Some(false)) => Fate::Removed,
            (_, Some(false)) => Fate::Absent,

            (Some(false), Some(true)) => Fate::Added,
            (Some(false), None) => Fate::MaybeAdded,
            (Some(true) | None, _) => Fate::Unread,
        };
        self.set(manager, name, fate);
    }

    /// Take over what Windows' own lists say about an install, or `None` when they don't settle it.
    pub(crate) fn note_new(&mut self, manager: Manager, name: &str, is_new: Option<bool>) {
        let fate = match is_new {
            Some(true) => Fate::New,
            Some(false) => Fate::Unchanged,
            None => Fate::Unread,
        };
        self.set(manager, name, fate);
    }

    pub fn merge(&mut self, other: Self) {
        for (manager, apps) in other.0 {
            for (name, fate) in apps {
                self.set(manager, &name, fate);
            }
        }
    }

    /// Whose the apps of `manager` are, by `records` in the order they were made.
    ///
    /// An app whose first change is a removal was there before, and is only told if it is still gone. One
    /// that was last seen missing was installed by hand if it is there now, and isn't in the result.
    ///
    /// A winget app is nix-win's only by [`Fate::New`]. What winget itself saw or missed, as in records from
    /// before there was that, settles nothing.
    pub fn since(records: &[Self], manager: Manager) -> Since {
        const UNSURE: &str = "a run that was to change it was stopped, or didn't see it come new or stay, \
                              so it is unknown if nix-win installed it";
        const BESIDE: &str = "it was installed beside another app, and others may need it by now";
        let mut first_and_last: BTreeMap<String, (&String, Fate, Fate)> = BTreeMap::new();
        for (name, fate) in records.iter().filter_map(|r| r.0.get(&manager)).flatten() {
            let fate = match fate {
                Fate::Added | Fate::MaybeAdded | Fate::Absent if manager == Manager::Winget => {
                    &Fate::Unread
                }
                fate => fate,
            };
            let seen = first_and_last.entry(key(manager, name));
            let seen = seen.or_insert((name, *fate, *fate));
            (seen.0, seen.2) = (name, *fate);
        }
        let mut since = Since::default();
        for (name, first, last) in first_and_last.into_values() {
            match (first, last) {
                (Fate::Removed | Fate::MaybeRemoved, Fate::Removed) => {
                    since.gone.push(name.clone())
                }
                (Fate::Removed | Fate::MaybeRemoved, _) | (_, Fate::Removed | Fate::Absent) => {}
                (Fate::Unread, _)
                | (_, Fate::MaybeAdded | Fate::MaybeRemoved | Fate::Unread | Fate::Unchanged) => {
                    since.left.insert(name.clone(), UNSURE.into());
                }
                (_, Fate::AddedBeside) => {
                    since.left.insert(name.clone(), BESIDE.into());
                }
                (_, Fate::Added | Fate::New) => since.ours.push(name.clone()),
            }
        }
        since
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
    /// Until its install runs, all that is known of a new app is that the plan found it missing.
    /// `is_new` tells which installs are of such an app.
    pub(crate) fn begin(plan: &Plan, is_new: impl Fn(&Change) -> bool) -> Self {
        let mut report = Self {
            problems: plan.problems.clone(),
            ..Self::default()
        };
        for change in plan.changes.iter().filter(|change| is_new(change)) {
            let apps = &mut report.apps;
            apps.set(change.manager, &change.name, Fate::Absent);
        }
        report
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
    fn only_apps_that_were_not_there_and_came_from_nix_win_are_ours() {
        use Fate::*;
        let record = |apps: &[(&str, Fate)]| {
            let apps = apps.iter().map(|(name, fate)| (name.to_string(), *fate));
            AppRecord(BTreeMap::from([(Manager::Npm, apps.collect())]))
        };
        let records = [
            record(&[
                ("back", Removed),
                ("gone", Removed),
                ("new", Added),
                ("tried", Added),
                ("changed", Added),
                ("killed", MaybeAdded),
                ("done-later", MaybeAdded),
                ("was-there", MaybeRemoved),
                ("unread", Unread),
                ("failed", Absent),
                ("lost", Added),
            ]),
            record(&[
                ("back", Added),
                ("tried", Removed),
                ("changed", MaybeRemoved),
                ("done-later", Added),
                ("was-there", Added),
                ("unread", Added),
                ("failed", Added),
                ("lost", Absent),
                ("was-there-too", Removed),
            ]),
            record(&[("more", Added), ("beside", AddedBeside)]),
        ];
        let kept = serde_json::to_string(&records).unwrap();
        let records: Vec<AppRecord> = serde_json::from_str(&kept).unwrap();
        let since = AppRecord::since(&records, Manager::Npm);
        assert_eq!(since.ours, ["done-later", "failed", "more", "new"]);
        assert_eq!(since.gone, ["gone", "was-there-too"]);
        assert!(
            since
                .left
                .keys()
                .eq(["beside", "changed", "killed", "unread"])
        );
        let records = [
            record(&[
                ("old", Added),
                ("then", Absent),
                ("new", New),
                ("tried", Unchanged),
            ]),
            record(&[("then", New), ("tried", New), ("last", Unchanged)]),
        ];
        let records = records.map(|AppRecord(apps)| {
            let apps = apps.into_values().map(|apps| (Manager::Winget, apps));
            AppRecord(apps.collect())
        });
        let since = AppRecord::since(&records, Manager::Winget);
        assert_eq!(since.ours, ["new", "tried"]);
        assert!(since.left.keys().eq(["last", "old", "then"]), "{since:?}");
        let none = Since::default();
        assert_eq!(AppRecord::since(&records, Manager::Scoop), none);
        assert_eq!(AppRecord::since(&[], Manager::Npm), none);
    }
}
