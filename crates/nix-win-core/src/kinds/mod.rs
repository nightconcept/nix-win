//! The kinds of plan entry, each behind one interface.

mod editor_extension;
mod file;
mod not_yet;
mod package;
mod session;
mod setting;

use std::collections::BTreeMap;
use std::path::Path;

use anyhow::{Result, bail};
use nix_win_system::Setting;
use serde_json::Value;

use crate::plan::Entry;

/// How the entries of one kind become a plan and what a switch applies. None of it looks at the PC.
pub trait Applier: Send + Sync {
    /// The `kind` of the entries, as `lib.nixWin.entry` has it.
    fn kind(&self) -> &'static str;

    /// Check an entry from the Nix modules and bring it to the form the plan keeps. It may become
    /// several, such as the files of a folder.
    fn prepare(&self, entry: Entry, prepare: &mut Prepare) -> Result<Vec<Entry>>;

    /// What the entry sets, such as a path or a name. Two entries for one target are refused.
    fn target(&self, entry: &Entry) -> Result<String>;

    /// The entry as a change of nova-nix's `pc-1` form, or `None` when win-rebuild applies it.
    fn pc_change(&self, _entry: &Entry, _plan_dir: &Path) -> Result<Option<Value>> {
        Ok(None)
    }

    /// The entry as what win-rebuild applies itself. Only for entries that `pc_change` leaves to it.
    fn own(&self, entry: &Entry, plan_dir: &Path) -> Result<Own>;
}

/// What becomes of an entry that nova-nix doesn't apply.
#[derive(Debug, Clone, PartialEq)]
pub enum Own {
    /// The switch reads, compares, applies and undoes every kind through this one type. Its record
    /// is what a kill, a rollback and `restore` are recovered from.
    Setting(Setting),
    /// This version can't apply it. What applying it would do, in a few words.
    NotApplied(String),
    /// An app. What happens to one depends on all of them, so `packages` compares and applies them
    /// together.
    App,
}

/// What `prepare` may use and add to.
#[derive(Debug, Default)]
pub struct Prepare {
    home: Option<String>,
    pub notes: Vec<String>,
    /// Contents the plan keeps a copy of, by their SHA-256.
    pub files: BTreeMap<String, Vec<u8>>,
}

impl Prepare {
    pub fn new(home: Option<String>) -> Self {
        Self {
            home,
            ..Self::default()
        }
    }

    /// The user's profile folder, with slashes and none at its end.
    pub fn home(&self) -> Result<&str> {
        match &self.home {
            Some(home) => Ok(home.trim_end_matches('/')),
            None => bail!("the config has no user"),
        }
    }
}

/// The appliers by kind. A crate that brings one adds it with `register`.
pub struct Appliers(BTreeMap<&'static str, Box<dyn Applier>>);

impl Appliers {
    pub fn standard() -> Self {
        let mut appliers = Self(BTreeMap::new());
        for kind in not_yet::KINDS {
            appliers.register(Box::new(not_yet::NotYet(kind)));
        }
        for kind in setting::KINDS {
            appliers.register(Box::new(setting::SettingApplier(kind)));
        }
        appliers.register(Box::new(file::FileApplier));
        appliers.register(Box::new(session::VariableApplier));
        appliers.register(Box::new(session::PathEntryApplier));
        for kind in crate::packages::KINDS {
            appliers.register(Box::new(package::PackageApplier(kind)));
        }
        appliers.register(Box::new(editor_extension::EditorExtensionApplier));
        appliers
    }

    /// Add an applier, in place of the one its kind had.
    pub fn register(&mut self, applier: Box<dyn Applier>) {
        self.0.insert(applier.kind(), applier);
    }

    pub fn get(&self, kind: &str) -> Result<&dyn Applier> {
        match self.0.get(kind) {
            Some(applier) => Ok(applier.as_ref()),
            None => bail!("this win-rebuild doesn't know the kind '{kind}'"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_registered_applier_replaces_the_one_before_it() {
        let mut appliers = Appliers::standard();
        let entry = Entry {
            kind: "startup".into(),
            level: crate::plan::Level::System,
            option: "startup.x".into(),
            needs_admin: false,
            value: Value::Null,
        };
        let refused = appliers.get("startup").unwrap();
        assert!(
            refused
                .prepare(entry.clone(), &mut Prepare::default())
                .is_err()
        );

        struct Startup;
        impl Applier for Startup {
            fn kind(&self) -> &'static str {
                "startup"
            }
            fn prepare(&self, entry: Entry, _: &mut Prepare) -> Result<Vec<Entry>> {
                Ok(vec![entry])
            }
            fn target(&self, _: &Entry) -> Result<String> {
                Ok("x".into())
            }
            fn own(&self, _: &Entry, _: &Path) -> Result<Own> {
                Ok(Own::NotApplied("x".into()))
            }
        }
        appliers.register(Box::new(Startup));
        let taken = appliers.get("startup").unwrap();
        assert!(taken.prepare(entry, &mut Prepare::default()).is_ok());
    }
}
