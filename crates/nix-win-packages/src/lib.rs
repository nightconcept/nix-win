//! Scoop, winget and npm for nix-win.
//!
//! Each manager works in three steps: `read` looks at the PC and changes nothing, `compare` is a pure
//! function from the wanted and the observed state to a [`Plan`], and `apply` carries the plan out and
//! returns a [`Report`]. One failed app never stops the others; [`Report::outcome`] names them all.

mod plan;
mod redact;
mod run;
mod version;

pub mod npm;
pub mod scoop;
pub mod winget;

#[cfg(test)]
mod ownership;
#[cfg(test)]
mod testing;

pub use plan::{Action, Activation, AppRecord, Change, Manager, Plan, Problem, Report, Since};
pub use redact::redact;
pub use run::{Cmd, Output, Runner, SystemRunner};

use std::collections::BTreeMap;

/// The newest version of each package asked for, and the lookups that failed.
#[derive(Debug, Default)]
pub struct Latest {
    pub versions: BTreeMap<String, String>,
    pub problems: Vec<Problem>,
}
