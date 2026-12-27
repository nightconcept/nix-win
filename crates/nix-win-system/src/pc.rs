//! The PC as the settings see it.

use anyhow::Result;

use crate::app::{Apps, LiveApps};
use crate::feature::{Features, LiveFeatures};
use crate::hibernate::{LivePower, Power};
use crate::registry::{LiveRegistry, Registry};
use crate::service::{LiveServices, Services};
use crate::task::{LiveTasks, Tasks};
use crate::tools::Tools;
use crate::win::own_sid;

/// Everything a setting may read or change.
pub struct Pc {
    pub registry: Box<dyn Registry>,
    pub services: Box<dyn Services>,
    pub features: Box<dyn Features>,
    pub tasks: Box<dyn Tasks>,
    pub apps: Box<dyn Apps>,
    pub power: Box<dyn Power>,
    /// The SID of the user the settings are for.
    pub user_sid: String,
}

impl Pc {
    /// This PC, as the user who runs the program.
    pub fn live() -> Result<Self> {
        Ok(Self {
            registry: Box::new(LiveRegistry::new()),
            services: Box::new(LiveServices::default()),
            features: Box::new(LiveFeatures::new(Tools::default())),
            tasks: Box::new(LiveTasks),
            apps: Box::new(LiveApps::new(Tools::default())),
            power: Box::new(LivePower::new(Tools::default())),
            user_sid: own_sid()?,
        })
    }
}
