//! Machine and desktop settings of a Windows PC, each of which can be read, compared, applied and
//! put back.
//!
//! [`Setting`] is one wanted setting, in the `kind` and `value` form of a plan entry. A switch goes
//! like this:
//!
//! 1. `record` for every setting, with the [`Record`] of the last generation where there is one.
//!    Save them all.
//! 2. `undo` those that the config dropped, in the reverse order, and `apply` the others. Both
//!    update the record: save it each time, also after an error.
//!
//! `undo` puts back only what nix-win wrote itself and what nobody changed since.
//!
//! What needs an administrator goes through [`elevate::run`], in one process for all of it. It
//! gives back a record for each operation, also when the user declines the prompt or the plan is
//! refused: save those. Only after an error, or for a result that is unknown, keep the ones saved
//! before.
//!
//! A new layout of the [`Taskbar`] needs [`Taskbar::restart`] once its policy is set.
//!
//! Everything reaches Windows through the traits in [`Pc`]. `testing` has a PC in memory.

mod app;
mod child;
pub mod elevate;
mod environment;
mod explorer;
mod feature;
mod file_manager;
mod files;
mod found;
mod hibernate;
mod own_file;
mod record;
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
pub use child::{output_with_us, output_with_us_for};
pub use environment::{Announcer, LiveAnnouncer, MachinePathEntry, MachineVariable, PathState};
pub use explorer::{Explorer, LiveExplorer, NoExplorer, Restart, Shell, restart_explorer};
pub use feature::{Features, LiveFeatures, OptionalFeature};
pub use file_manager::FileManager;
pub use files::{Files, LiveFiles};
pub use found::Found;
pub use hibernate::{Hibernate, LivePower, Power};
pub use own_file::{FileState, OwnFile};
pub use pc::{Folders, Pc};
pub use record::Record;
pub use registry::{
    Data, Hive, Key, Listing, LiveRegistry, RawValue, Registry, RegistryValue, ValueState,
    explorer_reads_at_start, nova_nix_takes,
};
pub use script::{ActivationScript, LiveScripts, ScriptRun, Scripts};
pub use service::{LiveServices, Running, Service, ServiceState, Services, StartType};
pub use setting::{
    Comparison, Kind, Outcome, Part, Setting, Undo, file_place, left_as_it_is, registry_place,
};
pub use shortcut::{Contents, Link, Shortcut, ShortcutState};
pub use startup::{Startup, StartupEntry, StartupSource, StartupState};
pub use task::{
    Day, FoundTask, LiveTasks, RunLevel, ScheduledTask, TaskDefinition, TaskFound, TaskState,
    Tasks, Trigger,
};
pub use taskbar::{BandValue, LayoutRead, Pin, Taskbar, TaskbarState};
