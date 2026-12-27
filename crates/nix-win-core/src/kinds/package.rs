use std::path::Path;

use anyhow::Result;

use super::{Applier, Own, Prepare};
use crate::plan::Entry;

/// The kinds of [`crate::packages`], which reads and applies them. This only lets them into a plan.
pub struct PackageApplier(pub &'static str);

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

    fn own(&self, _: &Entry, _: &Path) -> Result<Own> {
        Ok(Own::App)
    }
}
