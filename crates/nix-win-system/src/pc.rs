//! The PC as the settings see it.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use windows::Win32::System::Com::CoTaskMemFree;
use windows::Win32::UI::Shell::{
    FOLDERID_CommonStartup, FOLDERID_LocalAppData, FOLDERID_Profile, FOLDERID_Programs,
    FOLDERID_RoamingAppData, FOLDERID_Startup, KF_FLAG_DEFAULT, SHGetKnownFolderPath,
};
use windows::core::GUID;

use crate::app::{Apps, LiveApps};
use crate::environment::{Announcer, LiveAnnouncer};
use crate::explorer::{Explorer, LiveExplorer};
use crate::feature::{Features, LiveFeatures};
use crate::files::{Files, LiveFiles};
use crate::hibernate::{LivePower, Power};
use crate::registry::{LiveRegistry, Registry};
use crate::script::{LiveScripts, Scripts};
use crate::service::{LiveServices, Services};
use crate::shortcut::same_path;
use crate::task::{LiveTasks, Tasks};
use crate::tools::{Tools, administrator_environment};
use crate::win::own_sid;

/// Everything a setting may read or change.
pub struct Pc {
    pub registry: Box<dyn Registry>,
    pub files: Box<dyn Files>,
    pub services: Box<dyn Services>,
    pub features: Box<dyn Features>,
    pub tasks: Box<dyn Tasks>,
    pub apps: Box<dyn Apps>,
    pub power: Box<dyn Power>,
    pub explorer: Box<dyn Explorer>,
    pub scripts: Box<dyn Scripts>,
    pub announcer: Box<dyn Announcer>,
    pub folders: Folders,
    /// The SID of the user the settings are for.
    pub user_sid: String,
}

/// The folders of the user that settings read or change.
#[derive(Debug, Clone, Default)]
pub struct Folders {
    pub startup: PathBuf,
    /// The Startup folder of every user.
    pub common_startup: PathBuf,
    /// `Programs` in the Start menu, where Windows has it.
    pub programs: PathBuf,
    /// The same folder below the profile, where it is unless someone moved it. A config can only
    /// know this one.
    pub usual_programs: PathBuf,
    /// `User Pinned`, with the shortcuts of the taskbar's pins.
    pub pinned: PathBuf,
    /// Where nix-win keeps the taskbar's layout file and shortcuts, and nothing else. It is no
    /// part of the setting: one that a config could move would leave files where undoing doesn't
    /// look.
    pub taskbar: PathBuf,
    /// nova-nix's own.
    pub nova_nix: PathBuf,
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
            programs: known_folder(&FOLDERID_Programs)?,
            usual_programs: known_folder(&FOLDERID_Profile)?
                .join("AppData\\Roaming\\Microsoft\\Windows\\Start Menu\\Programs"),
            pinned: known_folder(&FOLDERID_RoamingAppData)?
                .join("Microsoft\\Internet Explorer\\Quick Launch\\User Pinned"),
            taskbar: known_folder(&FOLDERID_LocalAppData)?.join("nix-win\\taskbar"),
            nova_nix: known_folder(&FOLDERID_LocalAppData)?.join("nova-nix"),
        })
    }
}

impl Pc {
    /// This PC, as the user who runs the program.
    pub fn live() -> Result<Self> {
        if cfg!(test) {
            bail!("a unit test gets its PC from `testing`");
        }
        let tools = Tools::default;
        let own = known_folder(&FOLDERID_LocalAppData)?.join("nix-win");
        Ok(Self {
            registry: Box::new(LiveRegistry::new()),
            files: Box::new(LiveFiles),
            services: Box::new(LiveServices::default()),
            features: Box::new(LiveFeatures::new(tools())),
            tasks: Box::new(LiveTasks),
            apps: Box::new(LiveApps::new(tools())),
            power: Box::new(LivePower::new(tools())),
            explorer: Box::new(LiveExplorer::default()),
            scripts: Box::new(LiveScripts::new(tools(), own.join("scripts"), false)),
            announcer: Box::new(LiveAnnouncer),
            folders: Folders::live()?,
            user_sid: own_sid()?,
        })
    }
}

impl Pc {
    /// `path` as Windows has it: a file right below `Programs` in the usual Start menu is in the real
    /// one, which the user or a policy can have moved.
    pub(crate) fn in_the_start_menu(&self, path: &Path) -> Option<PathBuf> {
        let (usual, real) = (&self.folders.usual_programs, &self.folders.programs);
        let folder = path.parent()?.display().to_string();
        let is_usual = same_path(&folder, &usual.display().to_string());
        (is_usual && usual != real).then(|| real.join(path.file_name().unwrap_or_default()))
    }

    /// Keep the files that are nix-win's own in another folder.
    pub fn keep_files_in(&mut self, folder: &Path) {
        self.folders.taskbar = folder.join("taskbar");
        self.scripts = Box::new(LiveScripts::new(
            Tools::default(),
            folder.join("scripts"),
            false,
        ));
    }

    // The user can change this process's environment, the temporary folder and links below HKCU, so
    // nothing here relies on them. `user` may be another than the administrator who agreed.
    pub(crate) fn administrator(user: &str, folder: &Path) -> Result<Self> {
        let environment = administrator_environment(folder)?;
        let tools = || Tools {
            environment: Some(environment.clone()),
        };
        Ok(Self {
            registry: Box::new(LiveRegistry::new().refusing_links()),
            features: Box::new(LiveFeatures::new(tools())),
            apps: Box::new(LiveApps::new(tools())),
            power: Box::new(LivePower::new(tools())),
            scripts: Box::new(LiveScripts::new(tools(), folder.to_path_buf(), true)),
            user_sid: user.to_string(),
            ..Self::live()?
        })
    }
}
