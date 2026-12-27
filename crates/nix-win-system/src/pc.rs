//! The PC as the settings see it.

use crate::registry::{LiveRegistry, Registry};

/// Everything a setting may read or change.
pub struct Pc {
    pub registry: Box<dyn Registry>,
}

impl Pc {
    /// This PC, as the user who runs the program.
    pub fn live() -> Self {
        Self {
            registry: Box::new(LiveRegistry::new()),
        }
    }
}
