use std::path::Path;

use anyhow::{Context, Result};
use serde::Deserialize;

use super::{Applier, Own, Prepare};
use crate::plan::Entry;

/// Extensions of VS Code and the editors made from it.
pub struct EditorExtensionApplier;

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

    fn own(&self, entry: &Entry, _: &Path) -> Result<Own> {
        let Extension {
            editor,
            id,
            version,
            ..
        } = extension(entry)?;
        Ok(Own::NotApplied(format!(
            "install the {editor} extension {id} {version}"
        )))
    }
}
