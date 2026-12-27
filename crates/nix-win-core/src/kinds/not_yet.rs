use std::path::Path;

use anyhow::{Result, bail};

use super::{Applier, Own, Prepare};
use crate::plan::Entry;

pub const KINDS: &[&str] = &["fileManager", "startup", "taskbar"];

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

    fn own(&self, _: &Entry, _: &Path) -> Result<Own> {
        self.refuse()
    }
}
