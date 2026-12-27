use std::path::Path;

use anyhow::{Result, bail};
use serde_json::Value;

use super::{Applier, Comparison, Prepare};
use crate::plan::Entry;

pub const KINDS: &[&str] = &[
    "activationScript",
    "fileManager",
    "hibernate",
    "machinePathEntry",
    "machineVariable",
    "npm",
    "optionalFeature",
    "powershell",
    "registry",
    "removeApp",
    "scheduledTask",
    "scoop",
    "service",
    "startup",
    "taskbar",
    "winget",
];

pub struct NotYet(pub &'static str);

impl NotYet {
    fn refuse<T>(&self) -> Result<T> {
        bail!("not implemented yet in this win-rebuild ({})", self.0)
    }
}

impl Applier for NotYet {
    fn kind(&self) -> &'static str {
        self.0
    }

    fn prepare(&self, _: Entry, _: &mut Prepare) -> Result<Vec<Entry>> {
        self.refuse()
    }

    fn target(&self, _: &Entry) -> Result<String> {
        self.refuse()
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
