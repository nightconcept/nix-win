//! Machine and desktop settings of a Windows PC, each of which can be read, compared, applied and
//! put back.
//!
//! [`Setting`] is one wanted setting, in the `kind` and `value` form of a plan entry. Its `read`
//! gives a JSON state to record before the first `apply` and again after each one. `undo` takes
//! both, and puts the first back only where the PC still has the last. Read every setting before
//! applying the first, and undo in the reverse order.
//!
//! What needs an administrator goes through [`elevate::run`], in one process for all of it.
//!
//! Everything reaches Windows through the traits in [`Pc`]. `testing` has a PC in memory.

mod app;
pub mod elevate;
mod environment;
mod explorer;
mod feature;
mod file_manager;
mod files;
mod found;
mod hibernate;
mod registry;
mod script;
mod service;
mod setting;
mod shortcut;
mod startup;
mod task;
mod taskbar;
mod tools;
mod win;

pub mod pc;
#[cfg(any(test, feature = "testing"))]
pub mod testing;

pub use app::{Apps, DeprovisionApp, LiveApps, RemoveApp};
pub use environment::{Announcer, LiveAnnouncer, MachinePathEntry, MachineVariable, PathState};
pub use explorer::{Explorer, LiveExplorer, Restart, Shell, restart_explorer};
pub use feature::{Features, LiveFeatures, OptionalFeature};
pub use file_manager::FileManager;
pub use files::{Files, LiveFiles};
pub use found::Found;
pub use hibernate::{Hibernate, LivePower, Power};
pub use pc::{Folders, Pc};
pub use registry::{
    Data, Hive, Key, Listing, LiveRegistry, RawValue, Registry, RegistryValue, ValueState,
    explorer_reads_at_start, nova_nix_takes,
};
pub use script::{ActivationScript, LiveScripts, ScriptRun, Scripts};
pub use service::{LiveServices, Running, Service, ServiceState, Services, StartType};
pub use setting::{Comparison, Kind, Outcome, Setting, Undo};
pub use shortcut::{Contents, Link, Shortcut, ShortcutState};
pub use startup::{Startup, StartupEntry, StartupSource, StartupState};
pub use task::{
    Day, FoundTask, LiveTasks, RunLevel, ScheduledTask, TaskDefinition, TaskFound, TaskState,
    Tasks, Trigger,
};
pub use taskbar::{BandValue, Pin, Taskbar, TaskbarState};
