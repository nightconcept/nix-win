use std::path::Path;

use anyhow::{Result, bail};
use serde_json::Value;

use super::{Applier, Comparison, Prepare};
use crate::plan::Entry;

/// The kinds of [`crate::packages`], which reads and applies them. This only lets them into a plan.
pub struct PackageApplier(pub &'static str);

impl PackageApplier {
    fn refuse<T>(&self) -> Result<T> {
        bail!("{} entries are applied together, by `packages`", self.0)
    }
}

impl Applier for PackageApplier {
    fn kind(&self) -> &'static str {
        self.0
    }

    fn prepare(&self, entry: Entry, _: &mut Prepare) -> Result<Vec<Entry>> {
        Ok(vec![entry])
    }

    /// The whole value, so that only equal entries are one. `Wanted` brings the others together.
    fn target(&self, entry: &Entry) -> Result<String> {
        Ok(entry.value.to_string())
    }

    fn read(&self, _: &Entry) -> Result<Value> {
        self.refuse()
    }

    fn compare(&self, _: &Entry, _: &Value, _: &Path) -> Result<Comparison> {
        self.refuse()
    }

    fn apply(&self, _: &Entry, _: &Path) -> Result<()> {
        self.refuse()
    }

    fn undo(&self, _: &Entry, _: &Value) -> Result<()> {
        self.refuse()
    }
}
