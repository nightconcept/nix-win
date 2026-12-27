use std::path::Path;

use anyhow::{Context, Result, bail};
use serde::Deserialize;
use serde_json::Value;

use super::{Applier, Comparison, Prepare};
use crate::plan::Entry;

/// Extensions of VS Code and the editors made from it.
pub struct EditorExtensionApplier;

const REFUSAL: &str = "installing editor extensions is not implemented yet in this win-rebuild";

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Extension {
    editor: String,
    profile: String,
    id: String,
    version: String,
}

fn extension(entry: &Entry) -> Result<Extension> {
    serde_json::from_value(entry.value.clone())
        .context("the plan has an extension nix-win can't read")
}

impl Applier for EditorExtensionApplier {
    fn kind(&self) -> &'static str {
        "editorExtension"
    }

    fn prepare(&self, entry: Entry, _: &mut Prepare) -> Result<Vec<Entry>> {
        extension(&entry)?;
        Ok(vec![entry])
    }

    fn target(&self, entry: &Entry) -> Result<String> {
        let Extension {
            editor,
            profile,
            id,
            ..
        } = extension(entry)?;
        Ok(format!("{id} in the profile {profile} of {editor}"))
    }

    fn read(&self, _: &Entry) -> Result<Value> {
        Ok(Value::Null)
    }

    fn compare(&self, entry: &Entry, _: &Value, _: &Path) -> Result<Comparison> {
        let Extension {
            editor,
            id,
            version,
            ..
        } = extension(entry)?;
        Ok(Comparison::NotApplied(format!(
            "install the {editor} extension {id} {version}"
        )))
    }

    fn apply(&self, _: &Entry, _: &Path) -> Result<()> {
        bail!(REFUSAL)
    }

    fn undo(&self, _: &Entry, _: &Value) -> Result<()> {
        bail!(REFUSAL)
    }
}
