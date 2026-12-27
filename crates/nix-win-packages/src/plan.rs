use std::fmt;

use anyhow::{Result, bail};
use serde::{Deserialize, Serialize};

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

impl fmt::Display for Problem {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}: {}", self.manager, self.name, self.message)
    }
}

/// What `compare` found.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Plan {
    pub changes: Vec<Change>,
    /// Apps that can't be put as declared this time. The rest of the plan still applies.
    pub problems: Vec<Problem>,
    /// Reasons to change nothing at all. `apply` refuses a plan that has any.
    pub blockers: Vec<Problem>,
}

impl Plan {
    /// False when everything is already as declared.
    pub fn has_changes(&self) -> bool {
        self.changes.iter().any(Change::is_change)
    }

    pub(crate) fn push(
        &mut self,
        manager: Manager,
        name: &str,
        source: Option<&str>,
        action: Action,
    ) {
        self.changes.push(Change {
            manager,
            name: name.into(),
            source: source.map(Into::into),
            action,
        });
    }

    pub(crate) fn problem(&mut self, manager: Manager, name: &str, message: impl Into<String>) {
        self.problems.push(Problem {
            manager,
            name: name.into(),
            message: message.into(),
        });
    }
}

/// What `apply` did.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Report {
    pub done: Vec<Change>,
    pub problems: Vec<Problem>,
}

impl Report {
    /// The report of a plan before anything is done, or `Err` with the report to return when the plan
    /// must not be applied.
    pub(crate) fn begin(plan: &Plan) -> std::result::Result<Self, Self> {
        if plan.blockers.is_empty() {
            Ok(Self {
                done: Vec::new(),
                problems: plan.problems.clone(),
            })
        } else {
            Err(Self {
                done: Vec::new(),
                problems: plan.blockers.clone(),
            })
        }
    }

    pub(crate) fn problem(&mut self, manager: Manager, name: &str, error: &anyhow::Error) {
        self.problems.push(Problem {
            manager,
            name: name.into(),
            message: format!("{error:#}"),
        });
    }

    /// Record the outcome of one change; true when it worked.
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
    }

    /// An error with one line per problem, each naming its manager and app.
    pub fn into_result(self) -> Result<Vec<Change>> {
        if self.problems.is_empty() {
            return Ok(self.done);
        }
        let lines: Vec<_> = self.problems.iter().map(ToString::to_string).collect();
        bail!(lines.join("\n"))
    }
}
