//! The PC as the settings see it.

use std::path::PathBuf;

use anyhow::{Context, Result};
use windows::Win32::System::Com::CoTaskMemFree;
use windows::Win32::UI::Shell::{
    FOLDERID_CommonStartup, FOLDERID_RoamingAppData, FOLDERID_Startup, KF_FLAG_DEFAULT,
    SHGetKnownFolderPath,
};
use windows::core::GUID;

use crate::app::{Apps, LiveApps};
use crate::explorer::{Explorer, LiveExplorer};
use crate::feature::{Features, LiveFeatures};
use crate::hibernate::{LivePower, Power};
use crate::registry::{LiveRegistry, Registry};
use crate::script::{LiveScripts, Scripts};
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
    pub explorer: Box<dyn Explorer>,
    pub scripts: Box<dyn Scripts>,
    pub folders: Folders,
    /// The SID of the user the settings are for.
    pub user_sid: String,
}

/// Where Windows keeps shortcuts for the user.
#[derive(Debug, Clone, Default)]
pub struct Folders {
    pub startup: PathBuf,
    /// The Startup folder of every user.
    pub common_startup: PathBuf,
    /// `User Pinned`, with the shortcuts of the taskbar's pins.
    pub pinned: PathBuf,
}

fn known_folder(id: &GUID) -> Result<PathBuf> {
    // SAFETY: the path is a copy for the caller, freed once it is read.
    unsafe {
        let path = SHGetKnownFolderPath(id, KF_FLAG_DEFAULT, None)
            .context("ask Windows for one of its folders")?;
        let text = path.to_string();
        CoTaskMemFree(Some(path.0.cast()));
        Ok(text?.into())
    }
}

impl Folders {
    fn live() -> Result<Self> {
        Ok(Self {
            startup: known_folder(&FOLDERID_Startup)?,
            common_startup: known_folder(&FOLDERID_CommonStartup)?,
            pinned: known_folder(&FOLDERID_RoamingAppData)?
                .join("Microsoft\\Internet Explorer\\Quick Launch\\User Pinned"),
        })
    }
}

impl Pc {
    /// This PC, as the user who runs the program.
    pub fn live() -> Result<Self> {
        let tools = Tools::default;
        Ok(Self {
            registry: Box::new(LiveRegistry::new()),
            services: Box::new(LiveServices::default()),
            features: Box::new(LiveFeatures::new(tools())),
            tasks: Box::new(LiveTasks),
            apps: Box::new(LiveApps::new(tools())),
            power: Box::new(LivePower::new(tools())),
            explorer: Box::new(LiveExplorer::default()),
            scripts: Box::new(LiveScripts::new(tools(), std::env::temp_dir(), false)),
            folders: Folders::live()?,
            user_sid: own_sid()?,
        })
    }
}
