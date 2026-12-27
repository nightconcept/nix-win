use std::path::Path;

use anyhow::{Context, Result, bail};
use serde_json::Value;

use super::{Applier, Comparison, Prepare};
use crate::plan::Entry;

pub struct PackageApplier;

const REFUSAL: &str = "installing home.packages is not implemented yet in this win-rebuild";

impl Applier for PackageApplier {
    fn kind(&self) -> &'static str {
        "package"
    }

    fn prepare(&self, entry: Entry, _: &mut Prepare) -> Result<Vec<Entry>> {
        self.target(&entry)?;
        Ok(vec![entry])
    }

    fn target(&self, entry: &Entry) -> Result<String> {
        let name = entry.value["name"].as_str();
        Ok(name.context("the package has no name")?.to_string())
    }

    fn read(&self, _: &Entry) -> Result<Value> {
        Ok(Value::Null)
    }

    fn compare(&self, entry: &Entry, _: &Value, _: &Path) -> Result<Comparison> {
        Ok(Comparison::NotApplied(format!(
            "install {}",
            self.target(entry)?
        )))
    }

    fn apply(&self, _: &Entry, _: &Path) -> Result<()> {
        bail!(REFUSAL)
    }

    fn undo(&self, _: &Entry, _: &Value) -> Result<()> {
        bail!(REFUSAL)
    }
}
