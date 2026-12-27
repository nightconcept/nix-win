//! The kinds of plan entry, each behind one interface.

mod editor_extension;
mod file;
mod not_yet;
mod package;
mod session;

use std::collections::BTreeMap;
use std::path::Path;

use anyhow::{Result, bail};
use serde_json::Value;

use crate::plan::Entry;

/// How one kind of entry is read, compared, applied and undone.
///
/// `prepare`, `target` and `pc_change` make the plan and don't look at the PC. The rest does, and
/// is only called for entries that `pc_change` leaves to win-rebuild.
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

    /// What the PC has now, in a form that a generation can record and `undo` can put back.
    fn read(&self, entry: &Entry) -> Result<Value>;

    /// Doesn't look at the PC. `build` gives null for `live`, to find what is `NotApplied`.
    fn compare(&self, entry: &Entry, live: &Value, plan_dir: &Path) -> Result<Comparison>;

    fn apply(&self, entry: &Entry, plan_dir: &Path) -> Result<()>;

    /// Put back what `read` gave before nix-win first applied the entry.
    fn undo(&self, entry: &Entry, original: &Value) -> Result<()>;
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Comparison {
    Same,
    /// What applying the entry would do, in a few words.
    Differs(String),
    /// The plan carries the entry, and this version can't apply it.
    NotApplied(String),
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
            kind: "service".into(),
            level: crate::plan::Level::System,
            option: "services.x".into(),
            needs_admin: true,
            value: Value::Null,
        };
        let refused = appliers.get("service").unwrap();
        assert!(
            refused
                .prepare(entry.clone(), &mut Prepare::default())
                .is_err()
        );

        struct Service;
        impl Applier for Service {
            fn kind(&self) -> &'static str {
                "service"
            }
            fn prepare(&self, entry: Entry, _: &mut Prepare) -> Result<Vec<Entry>> {
                Ok(vec![entry])
            }
            fn target(&self, _: &Entry) -> Result<String> {
                Ok("x".into())
            }
            fn read(&self, _: &Entry) -> Result<Value> {
                Ok(Value::Null)
            }
            fn compare(&self, _: &Entry, _: &Value, _: &Path) -> Result<Comparison> {
                Ok(Comparison::Same)
            }
            fn apply(&self, _: &Entry, _: &Path) -> Result<()> {
                Ok(())
            }
            fn undo(&self, _: &Entry, _: &Value) -> Result<()> {
                Ok(())
            }
        }
        appliers.register(Box::new(Service));
        let taken = appliers.get("service").unwrap();
        assert!(taken.prepare(entry, &mut Prepare::default()).is_ok());
    }
}
