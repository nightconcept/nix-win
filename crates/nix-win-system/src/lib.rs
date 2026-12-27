//! Machine and desktop settings of a Windows PC, each of which can be read, compared, applied and
//! put back.
//!
//! [`Setting`] is one wanted setting, in the `kind` and `value` form of a plan entry. Its `read`
//! gives a JSON state to record before the first `apply`, and `undo` puts that state back. Read
//! every setting before applying the first, and undo in the reverse order.
//!
//! Everything reaches Windows through the traits in [`Pc`]. `testing` has a PC in memory.

mod app;
mod environment;
mod feature;
mod hibernate;
mod registry;
mod service;
mod setting;
mod task;
mod tools;
mod win;

pub mod pc;
#[cfg(any(test, feature = "testing"))]
pub mod testing;

pub use app::{Apps, DeprovisionApp, LiveApps, RemoveApp};
pub use environment::{MachinePathEntry, MachineVariable, PathState, announce_environment_change};
pub use feature::{Features, LiveFeatures, OptionalFeature};
pub use hibernate::{Hibernate, LivePower, Power};
pub use pc::Pc;
pub use registry::{
    Data, Hive, Key, Listing, LiveRegistry, RawValue, Registry, RegistryValue, ValueState,
    explorer_reads_at_start, nova_nix_takes,
};
pub use service::{LiveServices, Service, ServiceState, Services, StartType};
pub use setting::{Comparison, Kind, Outcome, Setting};
pub use task::{
    Day, FoundTask, LiveTasks, RunLevel, ScheduledTask, TaskDefinition, TaskFound, TaskState,
    Tasks, Trigger,
};
